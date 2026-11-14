# Brief for revision 3 of the deletion design (P05-T00)

Written by the coordinator on 2026-11-14. This is the complete instruction for
rewriting the deletion design. It will be reviewed by two independent
reviewers exactly once more (round 4); there is no round 5. The text they read
has to be final, consistent, and smaller than revision 2.

## 1. What you are editing

- Worktree: `/Users/stevemorin/c/bitrot-sanitation-s9fix`, branch
  `docs/p05-s9-design-fixes` (local only; do not push). Documents only: no
  Rust code, no migrations, no tests are written in this task.
- `docs/design.md`: section 9 (the clean pipeline) and every section that
  depends on it: §2 (status rules), §3.2 (`quarantine_items`, `clean_claims`,
  the planned migration 4), §6.2 and §6.3 (type checks and effects), §8.3
  (recovery), §12 (commands and flags), §13 (configuration), §14 (error
  codes), and the requirement trace table near the end.
- `PROJECTS.md`: the P05 entry (goal, out of scope, tests and tasks).
- `docs/reviews/2026-11-14-s9-resolution.md`: the table that maps review
  findings to their resolution.

Never touch `/Users/stevemorin/c/bitrot-sanitation` (the owner's live
checkout) or any other worktree. Do not use `git stash`.

## 2. What to read first

All under `/Users/stevemorin/c/bitrot-sanitation-reviews-tmp/`:

- `s9-triage-round3.md`: six decisions for revision 3, how each round-3
  finding is disposed of, and (at the end) three owner decisions. **Decision 1
  in that file, and every mention of "freeze", "lock" or "two renames" for
  worktrees, is superseded by section 3 below.**
- `s9-triage-round2.md`, `s9-triage.md`: earlier resolutions that still stand.
- The six review reports: `2026-11-14-s9-codex.md`, `-claude.md`,
  `-codex-round2.md`, `-claude-round2.md`, `-codex-round3.md`,
  `-claude-round3.md`. Their "Change/test" paragraphs are the acceptance bar.
- `2026-11-14-freeze-and-copy-prototypes.md`: observed behaviour of git and of
  copy tools. Facts 7 and 10 to 15 bind the quarantine and copy text.

Also `docs/requirements.md` in the worktree: FR-DEL-1 to FR-DEL-14.

## 3. Owner decisions (final; do not reopen, weaken or "improve" them)

**D-A. One more review round, with a stated threat model (owner's answer to
Q5).** In scope: a crash or kill at any point; several brot processes at once;
ordinary concurrent work by other tools and agents. For concurrent work by
other programs brot promises detection at defined points and effects that can
be undone where the platform allows, not exclusion. Out of scope: a program
that deliberately races brot's checks, and a hostile local user. Between
brot's own processes exclusion is achievable and is the promise. A listed
limit must be closed when a small change closes it.

**D-B. A worktree is deleted, not quarantined (owner, in their own words:
"if the worktree is already on the remote which it should be we can simply and
just delete it").** The owner's reasoning: a worktree is cleaned only when it
is finished with, which means either the work is done (committed, pushed,
usually in a pull request) or it has been explicitly abandoned. Either way the
commits can be had again from the remote, so nothing needs to be kept.
Therefore:

- The effect of cleaning a worktree is git's own `git worktree remove <path>`,
  run after the checks. No quarantine row, no capture rename, no move-back, no
  `git worktree repair`, no `git worktree lock`, no moving of git's
  administrative entry, no `object restore` for a worktree. The plan output
  says how to get the worktree back (`git worktree add <path> <branch>`, or
  from the backup ref for a detached HEAD).
- FR-DEL-4 already requires the check: "`worktree`: no uncommitted or
  untracked changes, and every commit is reachable from a remote branch."
  That check stays, and abandoning work that fails it is an override named
  per D-D.
- The "worktree archive mode" line under P05's Out of Scope stays as it is.

**D-C. A cross-volume quarantine is a copy, then verify, then delete (owner's
answer to Q4; FR-DEL-14 as written).** Section 5 says how.

**D-D. Overrides (owner's answer to Q6).** An override clears only the
refusals named with a repeatable `--override <key>` beside `--force` or
`--force-agent`. The eight never-overridable keys stay never overridable
(`locked`, `hidden-changes`, `unborn-head`, `operation-in-progress`,
`checked-out`, `symbolic-ref`, `partial-clone`, `remote-url`).
`--force-agent` requires `--reason <text>`. A human `--force` needs no reason:
remove the prompt for a human reason and `BROT205` for an empty answer. The
override is still logged with session and trust level.

**D-E. A record beside every quarantined item (owner).** "The quarantine file,
when it's moved to the quarantine area, should have a record file that shows
its original location next to it, so it's easy to determine its location by
just inspecting the quarantine files." Section 6 says how.

## 4. Worktrees: the disposition table (this is the acceptance bar)

Plain removal was reviewed in rounds 1 and 2. Every earlier finding about it
needs exactly one disposition in the new text: a refusal, a backup ref, git's
own non-forced check, an owner-accepted loss, or a listed residual. Observed
in a scratch repository on git 2.54.0 (Apple) on 2026-11-14:

| What exists in or with the worktree | What plain `git worktree remove` did | Disposition to write |
|---|---|---|
| Modified tracked file, or an untracked file | Refused: `fatal: '<path>' contains modified or untracked files, use --force to delete it` | brot's own check refuses first (`dirty-tree`, FR-DEL-4); git's non-forced check is the backstop at effect time, so a file created after brot's check is still refused. Keep `-c status.showUntrackedFiles=all` on the command |
| A commit on the worktree's branch, pushed | Kept | Nothing needed |
| A commit on the worktree's branch, not pushed, including one made after brot's check | Kept: the branch still pointed at it after removal | brot's check refuses unpushed commits (FR-DEL-4). A commit that lands after the check is not lost, because cleaning a worktree never deletes its branch. Say so; this answers Codex round 2 B3 for commits |
| Detached HEAD at a commit that is nowhere else | Removal succeeded; the commit was reachable from 0 refs and gone after `git gc --prune=now` | brot's check refuses (FR-DEL-4). brot also writes a backup ref for HEAD before removing, in every case (the local tracking ref can be stale, so the backup ref is the guarantee). Listed residual, owner-accepted: a commit made in a detached-HEAD worktree after that backup ref is written and before git finishes removing |
| Per-worktree refs (`refs/worktree/*`, `refs/bisect/*`, `refs/rewritten/*`) | Deleted with the administrative entry | Copied under the backup namespace in the same `update-ref` transaction as the HEAD backup (Codex round 3 B3) |
| The worktree's own reflog (older versions of amended or reset commits) | Deleted with the administrative entry | Owner-accepted loss; listed in §9.6. Do not pin reflog entries |
| A paused rebase, merge, cherry-pick, revert or bisect, including a rebase autostash | With a clean tree, removal succeeded and the state and autostash were gone | Non-overridable refusal `operation-in-progress` (second reviewer round 2, F-B2) |
| Files git ignores (`.env`, build output, a local database) | Deleted silently; removal succeeded | **Pending the owner's answer.** Write the conservative rule for now and mark it clearly "Pending owner decision (ignored files)": refusal `ignored-files` when an ignored entry lies outside `delete.worktree-disposable`, overridable by name. The coordinator will tell you if the owner chooses otherwise |
| A stash made in the worktree | Kept (`refs/stash` is shared) | Nothing needed |
| A locked worktree | Refused by git (exit 128) | Non-overridable refusal `locked` |
| A linked worktree nested inside this one | Refused by git as untracked content | brot's deny rule for a `.git` file below the root (F-M9), with git's check as the backstop |
| Submodules | `git worktree remove` refuses without `--force`, and `--force` also turns off git's dirty check | Refusal `submodules`, overridable by name; with that override brot passes `--force`, re-runs its own full check immediately before, and §9.6 lists the residual (a file created after that re-check is deleted). No other override selects `--force` |
| Index entries hidden from status (`skip-worktree`, `assume-unchanged`) that exist on disk | Not seen by git's check | Non-overridable refusal `hidden-changes` (as in revision 2) |

A row with no disposition would be a round-4 blocker. If you find a worktree
finding in the six reports that this table does not cover, add a row and tell
the coordinator in your hand-back.

## 5. The cross-volume copy stage (D-C)

It must not be a new kind of mechanism. It reuses decision 4 (phases recorded
before the step they announce) and decision 5 (area and attempt tokens) of
`s9-triage-round3.md`.

1. **Capture is always a same-volume exclusive rename.** An item whose volume
   differs from the central quarantine area's is captured into the
   beside-item area on its own volume, exactly as revision 2 does. After
   capture and verification the item is `held` there and complete. The clean
   has succeeded at this point whatever happens next.
2. **Transfer is a separate, later stage** that moves a `held` item from the
   beside-item area to the central area: copy, verify, then delete the source.
   A failed or refused transfer leaves the item `held` where capture put it,
   reported with the reason. Nothing is ever deleted on the strength of an
   unverified copy.
3. **Acceptance bar**: Codex round 1 findings 3 and 4, and the second
   reviewer's round 1 findings B5 and B7. Put a table in the design that maps
   each of their "Change/test" requirements to the sentence that meets it.
4. **What the text must define** (derive the details; these are the
   requirements):
   - A complete manifest: for every entry its relative path as bytes, type,
     size, mode, mtime, symlink text, hard-link group, extended-attribute
     names with a hash of each value, file flags, and a SHA-256 of the
     content. It is written into the destination attempt directory and flushed
     to permanent storage before anything else, and its digest is stored in
     the row.
   - The copy lands under a name that marks it unfinished (prototype fact 12:
     a killed copy leaves a truncated file under its final name, and a partial
     tree looks valid). Every destination entry is created exclusively, so a
     name collision on a case-insensitive or normalizing destination surfaces
     as an error and refuses the transfer (fact 11: every stock tool merged
     `README` and `readme` silently).
   - Flushing: on macOS only `F_FULLFSYNC` asks the drive to persist (fact
     14); say which call is used on each platform and what is not guaranteed.
   - Verification re-reads the destination against the manifest after the
     flush. It does not trust the copy primitive (fact 10: none preserved
     everything).
   - Refusal instead of a lossy copy: special files (a FIFO blocks a reader:
     never open one), hard links to files outside the tree, metadata the
     destination cannot hold, an unreadable entry.
   - Source stability across verification and removal (Codex round 1 #3):
     after verification the source is walked again and must match what was
     recorded when it was copied; any difference abandons the transfer and
     keeps the source as the authoritative copy. Each source entry's identity
     is checked again immediately before its unlink. State the remaining
     window honestly in §9.6.
   - A source that cannot be fully deleted (fact 13: an immutable flag or a
     read-only directory stops deletion partway): the verified central copy is
     the item; what is left of the source is recorded, reported and never
     removed automatically.
   - Recovery from a kill, by recorded phase and never by which paths exist: a
     table with one row per phase.
   - Restore across volumes: copy into a staging folder beside the original
     path, flush, verify against the stored manifest, then an exclusive
     same-volume rename into place (facts 7 and 15), with its own phase
     markers; only then is the central copy removed.
5. On Linux `/tmp` is often a separate tmpfs volume, so this stage is the
   common case there. All prototypes ran on macOS. Say so where the design
   lists what was and was not tried, and give the P05 test list a Linux case.

## 6. The record beside each quarantined item (D-E)

Do not add a file. Decision 5 already puts a token file in every attempt
directory. Make that file the owner's record: JSON holding a format version,
the object ID and type, the original path (define the encoding for a path
that is not valid UTF-8), the time of capture, the brot version, the attempt
token and area ID, and the command that restores it. It is written and
flushed before the capture rename. State that the database stays
authoritative and the file is for a person inspecting the folder, plus the
identity check of decision 5. Fix every sentence that says the attempt
directory holds only the payload, and make `hard` mode and purge remove the
record after the payload so their final `rmdir` succeeds.

## 7. Delete first

Revision 3 must be a net reduction outside section 5. Remove, everywhere:

- for worktrees: capture, move-back, `git worktree repair`, `git worktree
  lock`, any quarantine row or `restore` for a worktree, verification in a
  captured location;
- the lock file descriptor inherited by child processes (decision under F-B4);
- URL normalization for remotes (decision 2: exact string equality of the
  effective fetch and push URLs);
- the mount-root column (decision 5);
- every rule that infers state from which paths exist (decision 4);
- the prompt for a human override reason (D-D);
- every "Pending owner decision" marker except the one for ignored files.
  Q-A is decided (D-C), Q-C is decided (D-D), Q-D is decided (D-A). The Q-B
  marker is the ignored-files one;
- the §9.7 departure row for FR-DEL-14 (no longer a departure) and the reason
  half of the FR-DEL-9 row.

Add nothing beyond sections 3 to 6, decisions 2 to 6 of
`s9-triage-round3.md`, and that file's finding resolutions (ignoring the ones
that only served the worktree capture). The planned P05 schema change is
migration 4 (`src/migrations/004_clean_claims.sql`); list every column it adds
in one place.

## 8. PROJECTS.md

Rewrite the P05 tests-and-tasks list so that each line states one expectation
that matches revision 3. Fold in or delete every "Round 2" clause and every
line the new design contradicts (the round-3 review found six contradictions
between PROJECTS.md and the design). Keep the IDs stable where a line
survives; retire a dropped line with `[-]` and a one-clause reason rather
than renumbering. Update the P05-T00 note: decisions made on 2026-11-14,
round 4 pending, and the pass rule in section 9.

## 9. The pass rule for round 4 (write it into the P05-T00 note)

Each reviewer labels every finding with a severity, a component (rename core,
cross-volume copy, worktree removal, branch and remote branch, recovery,
other) and whether it is inside the threat model. Pass means zero blockers
inside the threat model from both reviewers. If the only blockers are in
worktree removal or in branch and remote-branch cleaning, P05 is narrowed to
files and folders. A blocker in the rename core, the copy stage or recovery
goes back to the owner. Owner decisions (section 3) are not findings.

## 10. Hand-back

Commit in logical steps with Conventional Commits, each message ending with
the line `Claude-Session: https://claude.ai/code/session_01HuEtW5qBg4F1Qg9dnQ8W5b`.
Then report:

1. A before-and-after list of mechanisms: what revision 2 had, what revision
   3 has, what was removed, what was added (the additions should all trace to
   section 5 or 6).
2. A table of every blocker and major from rounds 1 to 3 (both reviewers) with
   its disposition in revision 3 and the section that carries it. Flag any
   you could not dispose of.
3. Every place where you had to choose something this brief did not decide.
4. Any contradiction you found between the requirements, the owner decisions
   and the prototype facts.
5. The line counts of §9 before and after.
