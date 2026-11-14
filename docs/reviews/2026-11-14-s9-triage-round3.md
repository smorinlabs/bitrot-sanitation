# Triage of the round-3 reviews of design §9 (P05-T00 gate)

Coordinator notes, 2026-11-14. Round 3 reviewed the text at `be857af` against
the stated threat model. `2026-11-14-s9-codex-round3.md` reports 8 blockers,
2 majors and 1 minor group, all inside the threat model, and judges the threat
model itself defensible. It confirms 30 round-2 findings resolved.

## Trajectory, and what it says

| Round | Codex blockers | Second reviewer blockers |
|---|---|---|
| 1 | 13 | 9 |
| 2 | 11 | 4 |
| 3 | 8 | pending when written |

Seven of the eight round-3 blockers are in mechanisms that revision 2 added:
worktree capture followed by `git worktree repair` and `git worktree remove`
(B1, B2, M1), URL normalization (B4), passing a URL value to git (B5), the
same-path exemption (B6), and inferring recovery state from which paths exist
(B7, B8). Only B3 (private worktree refs) is in older text. Patching each
mechanism again would add more of the same. Revision 3 is therefore a
simplification: fewer irreversible effects, and no inference from path names.

## Decisions for revision 3

**1. A worktree clean becomes a quarantine. Nothing is destroyed at clean time.
(Owner decision Q-E; resolves B1, B2, B3, M1 and most of Q-B.)**
- Effect order: `git worktree lock --reason "brot quarantine <obj-id>/<n>"` on
  the worktree, then one exclusive rename of its directory into the quarantine
  area, then verification in the captured location. A locked worktree is never
  pruned, so the administrative entry under `<common-dir>/worktrees/<name>/`
  stays in place with its HEAD, index, reflog, private refs and any autostash.
  No `git worktree repair` and no `git worktree remove` run at clean time.
- Restore: exclusive rename back, then `git worktree unlock`. The path is the
  same as before, so no repair is needed.
- Purge (after retention, or `quarantine purge <id>`): in one `update-ref`
  transaction, back up HEAD and every private ref of that worktree
  (`refs/worktree/*`, `refs/rewritten/*`, `refs/bisect/*`, and an autostash
  commit if present) under immutable backup refs; then unlock and
  `git worktree remove --force <original path>` to drop the administrative
  entry (the directory is already gone from that path); then delete the
  quarantined directory with the purge procedure.
- `hard` mode is not offered for worktrees (`BROT203`). `trash` is not offered
  either.
- The `ignored-files` refusal (Q-B) is no longer needed at clean time, because
  ignored files are kept for the retention period. The plan still lists them.
  The checks that protect unpushed or uncommitted work stay as refusals.
- Remaining limit, stated in §9.6: a process that still has the quarantined
  directory open and commits during the instant of a purge loses that commit.

**2. Remote branches are addressed by remote name again, with exact URL
equality. (Resolves B4, B5.)**
- Registration records the effective fetch URL and the effective push URL of
  the remote (what `git ls-remote --get-url <remote>` and
  `git remote get-url --push --all <remote>` print), credentials stripped.
  The push URL goes in `locator_json`, not in the key.
- Stage 4 and step 10b require: exactly one push URL; both effective URLs equal
  the recorded ones as strings. No host-and-path normalization. A row written
  before the push URL was recorded passes only when push and fetch URLs are
  equal.
- Fetch and push use the remote name, so git applies its own URL rewriting
  exactly once, the same way the two query commands did. Repointing a remote
  inside the window between step 10b and the push is a deliberate race and is
  listed as outside the threat model.
- The fetch also gets `--no-auto-maintenance` and `--no-write-commit-graph`
  (M2), on top of `--refmap=`, `--no-tags`, `--no-recurse-submodules`.

**3. Objects that share a path are claimed as one group. (Resolves B6.)**
The same-path exemption in step 6e stays (each alias must itself be cleanable),
and step 10a writes a claim row for every object in the group in the same
transaction, so every alias is `cleaning` and every writer gets `BROT508`.
Step 10d and the release path act on the whole group. P05 also adds: `object
register` refuses a path type that contradicts what is on disk (a directory
registered as `file`, a linked worktree registered as `directory`).

**4. Recovery reads recorded phases, never path presence alone. (Resolves B7.)**
The `quarantine_items` row gets phase timestamps written in their own
transactions before the step they announce: `captured_at`, `verified_at`,
`destroy_started_at`. Recovery decides from the phase: a row with
`destroy_started_at` whose item is absent means the destruction completed, so
the object ends `cleaned`, whatever now sits at the original path.

**5. Evidence is available only when the quarantine area proves its identity.
(Resolves B8.)**
Each quarantine area `<area>/<machine_id>/` holds a marker file with a random
area ID, recorded in every row that uses it, and each attempt directory holds
the row's own token. Recovery, restore and purge act only when both match.
Otherwise the evidence is unavailable and nothing changes. The explicit exit
for a row whose area will never come back is `doctor --fix --assume-lost`.
The mount-root column is dropped.

**6. The P05 test list is rewritten, not appended to. (Resolves I1.)**
Each test states one expectation that matches the revised design; the
"Round 2" clauses are folded in and the contradicted sentences removed. C4
lists every permitted move.

---

# Addendum: second round-3 review merged

`2026-11-14-s9-claude-round3.md` reports 6 blockers, 7 majors and 11 minors
inside the threat model, most verified by experiment, and judges the threat
model defensible with two corrections: between brot's own processes exclusion
is achievable and must be the promise, and a listed limit must be closed when a
small change closes it. Blockers per round for this reviewer: 9, 4, 6.

How the simplification above disposes of its findings (IDs prefixed `F-`):

| # | Finding | Resolution in revision 3 |
|---|---|---|
| F-B1 | Step 6e exception 1 trusts the child's `quarantined` status, not its path: a re-created and re-registered child is deleted with the parent | The exception applies only when `locate` on the child's original path is gone (checked in 6e and again in 10a) and no registration or blocker on the child is newer than the row's `moved_at`; otherwise `BROT503` |
| F-B2 | Step 6e no longer covers a registered worktree or branch whose repository lies under the root | Restore the round-1 rule: such an object is inside the set |
| F-B3 | The stale-entry plan for a `gone` worktree is not bound to the directory still being absent | A stored `gone` object that `locate` finds present is corrected and refused (`BROT502`). The stale-entry plan lists the path as a root that must be absent, re-checked at step 10b and immediately before the effect (`BROT509`) |
| F-B4 | A daemon started by a git child (fsmonitor, credential cache) keeps the inherited lock, so a crashed claim never ends | Lock inheritance is removed. It was added for an orphaned `git worktree remove`; revision 3 runs no long-lived destructive git child while a claim can still be released (decision 1), and recovery reads recorded phases (decision 4). Every git child runs with `-c core.fsmonitor=false -c gc.auto=0 -c maintenance.auto=false`, and local git children get a timeout |
| F-B5 | Recovery releases a worktree claim without `git worktree repair <original>` | No repair exists in revision 3: the worktree is locked before the move and returns to the same path |
| F-B6 | `object restore` under a `cleaning` object's roots is not refused; a pin or blocker on a same-path object after the claim is overwritten | `object restore` refuses with `BROT508` when the original path lies under a `cleaning` object's roots. Same-path objects are claimed as one group (decision 3) |
| F-M1 | The prune-window limit is mis-stated and closable | `git worktree lock` before the capture (decision 1) |
| F-M2 | The `submodules` override can never succeed; `git status` fails in the captured location | Verification after capture does not run git in the moved tree. It compares the file manifest with step 6a's and re-reads the administrative entry's HEAD and index identity. The nested-worktree deny rule excludes a submodule's `.git` file (its target is under `modules/`, not `worktrees/`). The `submodules` refusal stays overridable; with the override the purge uses `--force` |
| F-M3 | PROJECTS.md contradicts the design in six places | The P05 list is rewritten (decision 6) |
| F-M4 | `--assume-lost` accepts a healthy `held` row | It applies only when the row's evidence is unavailable or its item is missing; otherwise `BROT503` |
| F-M5 | `held`-row recovery reads path presence only | Restore writes `restore_started_at` before its rename. "Item absent, original present" means `restored` only with that marker; without it the row is reported missing and the object is never made `active` without a registration. Identity uses the area and attempt tokens (decision 5) |
| F-M6 | The central quarantine area follows `XDG_DATA_HOME`, not the database | The central area lives beside the database file, like the locks |
| F-M7 | A bind-mounted file passes the mount check | The mount check applies to every entry, files included |
| F-minor | 11 items (m1 to m11) | Fix all. m2: add `--no-write-fetch-head`. m6: store the mode on the claim row. m7: a `quarantined` same-path object is not exempt. m9: the beside-item area is named per user (`.brot-quarantine-<uid>/`). m11: step 2a defines canonicalization for a path that is expected to be absent |

---

# Prototype of decision 1 (worktree quarantine by lock and rename)

Run on 2026-11-14 in a scratch repository, Apple git 2.54.0, before sending any
revision. Result: the idea works for retention but has two costs that the
owner must weigh, so decision 1 is a proposal, not a default.

| Question | Observed |
|---|---|
| Does a locked entry survive `git worktree prune` after its directory is moved away? | Yes. It is listed as `locked` and kept |
| Do its HEAD and a private ref (`refs/worktree/saved`) survive `git gc --prune=now`? | Yes |
| Is the branch still "checked out" there? | Yes. `git branch -d feat` fails with "cannot delete branch 'feat' used by worktree at …", and `git switch feat` in the main checkout fails the same way, for as long as the entry exists |
| Can that be avoided? | Yes: detaching the entry's HEAD (`git --git-dir=<common>/worktrees/<name> update-ref --no-deref HEAD <sha>`) frees the branch, and `git branch -d feat` then works. A restore returns a worktree on a detached HEAD |
| Can a new worktree be added at the same path during retention? | No. `git worktree add` refuses ("use 'add -f -f' to override, or 'unlock' and 'prune' or 'remove' to clear") until the item is restored or purged |
| Restore (move back, `git worktree unlock`) | Works; files including an ignored `.env` are intact; no repair needed |
| A worktree the user had already locked | `git worktree lock` fails ("already locked, reason: user"). The reason text is in `<common>/worktrees/<name>/locked`, so brot's own lock can be told from the user's |
| Purge when a different directory now sits at the original path | `git worktree remove --force <path>` refuses ("validation failed … '.git' does not exist") and leaves both the directory and the entry. The entry can then only be dropped by unlocking and `git worktree prune`, which acts on every worktree |

Consequences for the options the owner will see:
- Lock-and-keep keeps everything recoverable for the retention period, but the
  worktree's path cannot be reused until purge, and the branch is freed only by
  detaching the quarantined entry's HEAD.
- Removing the administrative entry at clean time frees the path and the branch
  at once, but a restore can then return only a plain directory, not a working
  worktree.

---

# Prototype of a better option: freeze the worktree by two renames

Run on 2026-11-14 in a scratch repository, Apple git 2.54.0. A linked worktree
has two parts: its directory, and git's administrative entry for it at
`<common-dir>/worktrees/<name>/` (HEAD, index, reflog, private refs, any
rebase state). The test moved the administrative entry into a brot-owned
directory inside the git directory (`<common-dir>/brot/quarantine/…/admin`) and
the worktree directory into quarantine.

| Question | Observed |
|---|---|
| Does git still see the worktree? | No. `git worktree list` shows only the main checkout |
| Can anything still commit in the moved directory? | No. `git status` and `git commit` there fail with "not a git repository", so the state is frozen |
| Is the branch free at once? | Yes. `git branch -D feat` deleted it; nothing reports it as "used by worktree" |
| Is the frozen state complete? | The moved entry holds `HEAD`, `index`, `logs`, `ORIG_HEAD`, `refs/worktree/saved`, `commondir`, `gitdir` |
| Does git tolerate the extra directory? | `git fsck` and `git gc` ran normally and left it alone. `fsck` reported the worktree's commit as dangling once its branch was deleted, so brot must pin HEAD, private refs and reflog tips under backup refs when it freezes |
| Exact restore (both moved back, branch still present) | The worktree is listed again on its branch, with its modified file and its untracked `.env` exactly as before |
| Restore after the branch was deleted | HEAD is unborn until re-pointed at the saved commit (`git update-ref --no-deref HEAD <sha>`); after that the state is as before, on a detached HEAD |
| A worktree created with `--relative-paths` | Freeze and restore work |

What this removes from the design: `git worktree remove`, `git worktree repair`,
`git worktree lock`, the inherited lock descriptor, and every destructive git
child process for worktrees. Clean becomes two renames plus additive ref
creation; purge deletes two brot-owned directories. Order: back up refs, rename
the administrative entry first (so there is never a prunable entry), then
rename the directory, then compare the frozen state with the approved one and
move both back if it differs.

Cost: brot moves a directory inside git's own data directory. The layout is
documented (gitrepository-layout, `worktrees/<id>/`) and has been stable since
git 2.5, but it is git's internal structure, not a command.

This is the option the coordinator would recommend to the owner. It is still an
owner decision: PROJECTS.md lists a worktree archive mode as out of scope for
P05, and this is close to one.

---

# Note for the next revision: migration numbers

P03 now adds migration 3 (indexes on `notes(object_id)`, `object_links(dst)`,
`quarantine_items(object_id)`, found by the review of the P03 pull request).
The P05 schema change described in the design as "migration 3" (the
`clean_claims` table and the new `quarantine_items` columns) is therefore
migration 4. Renumber it everywhere in the design and in PROJECTS.md.

Done on 2026-11-14: commit `2e1e96b` on `docs/p05-s9-design-fixes` renames it
to migration 4 (`src/migrations/004_clean_claims.sql`, fixture at schema
version 3). The branch also has main at `v0.4.1` merged in (`02c5eeb`). P06
(cloud resources, `feat/p06-cloud`) adds no migration, so 4 stays correct
whichever of P05 and P06 merges first. The copies under `docs/reviews/` keep
"migration 3" because they record what the reviewers read.

---

# Owner decision Q5, 2026-11-14: option A

Asked as one question with three options (A simplify and one last round, B
narrow P05 to files and folders, C keep iterating). The owner chose
**A: Simplify, one last round**. As put to the owner, A means:

- Revision 3 of the deletion design is a simplification. A worktree clean
  destroys nothing: git's administrative entry for the worktree and the
  worktree's directory both move into quarantine (the "freeze by two renames"
  prototype above), and a restore moves both back. This settles Q-E.
- The threat model is stated and in force: in scope are a crash or kill at any
  point, several brot processes at once, and ordinary concurrent work by other
  tools; out of scope are a program that deliberately races brot's checks and a
  hostile local user. This settles Q-D.
- Both reviewers get exactly one more round (round 4). If round 4 still finds
  blockers inside the threat model, the coordinator stops and falls back to
  option B (narrow P05 to files and folders). There is no round 5.
- Accepted costs: brot moves a directory inside git's own data directory, and
  the freeze is close to the "worktree archive" that PROJECTS.md lists as out
  of scope for P05, so that scope line changes.
- P06 (draft PR #11) ships after P05.

Still open with the owner, each a departure from a written requirement and
each written into the design as a working default: Q-A, cross-volume
quarantine never copies (FR-DEL-14); Q-C, an override clears only the refusals
named with `--override <key>` (FR-DEL-9). Q-B (ignored files in a worktree)
is no longer a clean-time question, because a frozen worktree keeps them for
the retention period.

---

# Owner decision Q4 (Q-A), 2026-11-14: option B, copy, verify, delete

Asked as one question with three options (A never copy, quarantine beside the
item; B follow FR-DEL-14, copy, verify, delete; C refuse to quarantine on other
volumes). The recommendation was A. The owner chose **B**.

Consequences recorded by the coordinator:

- FR-DEL-14 is followed as written, so it is no longer a departure. Its row in
  design §9.7 and every "Pending owner decision Q-A" marker go.
- Revision 3 is no longer purely a simplification: it carries a cross-volume
  copy stage. To keep that stage from being a new kind of mechanism, it is a
  separate, later stage after a same-volume capture: the item is first renamed
  into a brot-owned folder on its own volume (complete and safe there, exactly
  the rename path), then copied to the central area, verified against a
  manifest that is written and flushed first, and only then is the source copy
  deleted. It reuses the phase markers and area tokens of decisions 4 and 5.
  The worktree freeze therefore stays two renames; the frozen directory is
  moved across volumes by the same later stage as any other held directory.
- Acceptance bar for the copy stage: the "Change/test" text of Codex round 1
  #3 and #4 and of the second reviewer's round 1 B5 and B7. Where a copy
  cannot carry something faithfully, brot refuses the copy and keeps the
  source where the capture put it.
- The fallback promised under Q5 ("if round 4 still finds blockers, narrow P05
  to files and folders") does not cover a blocker in the copy stage or in the
  rename core, because both live in files and folders. Pass rule for round 4:
  every finding is tagged by component (rename core, cross-volume copy,
  worktree freeze, remote branch). Zero blockers inside the threat model from
  both reviewers is a pass. Blockers only in the freeze or remote-branch
  components: narrow P05 as promised. A blocker in the copy stage or the
  rename core: back to the owner.
- On Linux `/tmp` is often a separate tmpfs volume, so the copy stage is the
  common case there. All prototypes ran on macOS.

---

# Owner decision Q6 (Q-C), 2026-11-14: named overrides; only an agent needs a reason

Asked in two steps. The owner's own words to the first question were "Agent
needs a reason human doesn't"; the follow-up answer was option A, "Named;
eight stay refused".

- An override clears only the refusals named with a repeatable
  `--override <key>` beside `--force` or `--force-agent`.
- The eight never-overridable refusal keys stay never overridable (`locked`,
  `hidden-changes`, `unborn-head`, `operation-in-progress`, `checked-out`,
  `symbolic-ref`, `partial-clone`, `remote-url`).
- `--force-agent` requires `--reason <text>`. A human `--force` needs no
  reason: the design's prompt for a human reason, and `BROT205` for an empty
  answer, are removed. This is FR-DEL-9's reason rule as written. Codex round 1
  #18 ("a human override had no reason source") is declined by owner decision;
  the override is still logged with the session and trust level, and an empty
  reason.
- FR-DEL-9 keeps one departure in §9.7: named keys and the eight
  never-overridable refusals. The "Pending owner decision Q-C" markers go.

No owner decision about the deletion design is open after this. Owner
decisions are not review findings: the round-4 briefs say so.

---

# Owner decision on worktrees, 2026-11-14: delete, do not freeze

After the three answers above, the owner wrote (their words): "if the worktree
is already on the remote which it should be we can simply and just delete it
… the work tree should logically be cleaned up only when they're ready. When
they're ready, it means one of two things: we've decided to abandon it; we've
decided we're already done with the work, so the work's committed, put into a
PR, and already pushed to the remote. Either way, we've decided explicitly
that it's safe to delete." And: "The quarantine file, when it's moved to the
quarantine area, should have a record file that shows its original location
next to it, so it's easy to determine its location by just inspecting the
quarantine files."

This supersedes decision 1 above and the worktree part of option A of Q5:

- A worktree clean is git's own `git worktree remove` after the FR-DEL-4
  checks. No quarantine, freeze, capture, repair, lock or restore for
  worktrees. "Worktree archive mode" stays out of scope for P05.
- The prototype of the freeze (`2026-11-14-freeze-and-copy-prototypes.md`)
  independently showed it was not "two renames": surviving garbage collection
  needed five kinds of backup refs, an exclusive rename, and a branch
  recreation step.
- Each quarantined item gets a record file beside it (the per-attempt token
  file of decision 5, made human-readable).

Follow-up question on ignored files, three options (A refuse unless build
output, recommended; B always delete; C refuse on any ignored file). The
owner chose **B: always delete them**. The plan lists them; there is no
`ignored-files` refusal and no `delete.worktree-disposable` setting. The
first reviewer's round 1 finding about an ignored `.env` is declined by owner
decision.

Owner-accepted losses for a worktree clean, stated to the owner with no
objection: files git ignores; the worktree's own reflog; a commit made on a
detached-HEAD worktree after the HEAD backup ref is written and before git
finishes removing.

Scratch test of plain `git worktree remove` (git 2.54.0, Apple), run by the
coordinator: a commit on the branch made after the check stayed on the branch;
modified or untracked files and a nested worktree were refused by git; a
worktree holding only ignored files was removed with them; a detached-HEAD
commit was reachable from 0 refs afterwards and gone after `git gc
--prune=now`; a paused rebase with autostash on a clean tree was removed
without complaint; a locked worktree was refused (exit 128).

Pass-rule components for round 4 are now: rename core, cross-volume copy,
worktree removal, branch and remote branch, recovery, other. The full brief
for revision 3 is `s9-revision3-brief.md`.

---

# Owner sign-off on three departures, 2026-11-14

Asked as one question after revision 3 was drafted; the owner chose "Approve
all three".

1. FR-DEL-3a: besides `restore` and `purge`, four operations may remove
   quarantine entries the database records: `object clean --mode hard` (the
   item it just captured), the copy stage (the source of a verified copy, and
   an unfinished copy it abandons), `doctor --fix` (finishing a started
   deletion, removing an unfinished copy), and removal of emptied brot-owned
   directories.
2. FR-DEL-7: the backup ref is `refs/brot/backup/<object-id>/<k>`, one
   immutable ref per attempt.
3. FR-DEL-7: the remote-branch delete uses the full ref name,
   `git push --force-with-lease=refs/heads/<name>:<sha> <remote> :refs/heads/<name>`.

`docs/requirements.md` stays unchanged; design §9.7 lists them as approved.
No owner decision about the deletion design is open.

---

# Coordinator checks before round 4, 2026-11-14

Found by the coordinator's own read of the copy stage and fixed before the
reviewers saw the text:

- Step T10 (and R7) compared each source entry with values recorded at copy
  time, including mtime, ctime and link count, before unlinking it. Observed
  on APFS: deleting a child changes its parent directory's mtime, ctime and
  link count; unlinking one hard link changes the other name's ctime and link
  count. Every directory transfer would have ended `transferred-source-left`.
- The stage's rule "refuse rather than copy with a loss" contradicted §9.6,
  which lists access-control lists and sparse layout as not carried. The rule
  is narrowed to what the manifest covers. Stated to the owner as accepted
  limits of the Q4 answer.
- A read-only directory or an immutable flag, carried faithfully onto brot's
  own copy, stopped `hard`, purge, abandon, T10 and R7. One rule now lets brot
  relax owner permission on a directory, and a user flag on an entry with no
  link outside the item, inside its own attempt directories before deleting.

Gate text added: a blocker labelled `other` goes back to the owner; on a pass
the author fixes the majors and each reviewer confirms only its own.
