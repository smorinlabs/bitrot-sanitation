# Final confirmation, second reviewer (Claude), at `da7c3fc`

Saved by the coordinator on 2026-11-14 from the reviewer's hand-back.
Experiments in the reviewer's scratch directory (`e14`, `e15`).

Confirmation: NOT CLOSED

| Item | Verdict | One sentence |
|---|---|---|
| Stale entry, unpushed submodule commits (the reported problem) | closed | The scenario stops at stage 7 on `submodule-unpushed-commits`, raised alone; the command as written printed the commit against a hand-deleted worktree. |
| Stale entry, the entry's index row | closed | `git --git-dir=<entry> diff-index --cached --name-status HEAD` printed the staged paths, and nothing when the index equals HEAD. |
| Stale entry, the submodule index row | closed | The written command printed the staged path for the repository under `modules/lib`. |
| Stale-entry table as a whole | not closed | A paused operation inside a submodule repository under the entry has no test, so its autostash commit is deleted with no refusal. |
| Does the fix introduce a problem | no blocker or major | Every command ran without the missing directory; every refusal or stop happens at stage 4, before any claim. |
| Minor points 2, 4, 5, 6, 7 | applied as meant | |

## Not closed: a paused operation inside a submodule repository under the entry

Blocker by the round-4 definition; component worktree removal, stale-entry
plan; reproduced with git.

1. Linked worktree W has an initialized submodule `lib`; every commit of
   `lib` is on a remote-tracking branch.
2. In `lib` the user has an uncommitted edit and runs
   `git rebase -i --autostash`, which stops at an `edit` step. Only the file
   `modules/lib/rebase-merge/autostash` names the autostash commit.
3. The directory W is removed without git. Git lists W as prunable.
4. `brot object clean` on the `gone` worktree: every row of the table answers
   "nothing".
5. `git worktree remove <path>` exits 0. The autostash commit is then in no
   repository.

The reviewer: "The hole exists only for a stale entry that has a `modules/`
directory. Every other row of the table held in my runs." Smallest change,
for a follow-up: apply the operation-in-progress file tests to every
repository the `modules/` walk finds.

## Lesser points, for a follow-up list

- Live worktree, same state: only `submodules` is raised, and
  `git worktree remove --force` under that named key deletes the autostash
  unlisted. The class of the original M3 (a named override with an unseen
  cost), not a blocker.
- An entry made with `git worktree add --no-checkout` has no index file; the
  index row then prints every tracked path as `D`, so `dirty-tree` is raised
  with nothing staged. Clearable by name.
- A `BROT103` stop (an unreadable repository, a stray file under `modules/`,
  a submodule with no commit) leaves an entry brot cannot clean; the message
  should say that the person can drop the entry with git.
- Without `--work-tree` the submodule command exits 128, as the text says.
