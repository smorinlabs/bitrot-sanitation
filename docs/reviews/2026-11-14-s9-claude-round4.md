# Round 4, second reviewer (Claude): deletion design at `915b66c`

Saved by the coordinator on 2026-11-14 from the reviewer's hand-back (the
reviewer returns its report as a reply and writes no file). Scratch
experiments (Apple git 2.54.0, `file://` and local remotes, no network) were
under
`/private/tmp/claude-501/-Users-stevemorin-c-bitrot-sanitation-p02/3a1af2b4-b3ec-4491-b4da-dfe643a29c2a/scratchpad/s9r4-claude/`
(`e1`–`e6`, `e8`, `e10`).

Gate: BLOCKED
Blockers inside the threat model: 1. Majors: 4. Minors: 14.

| ID | Severity | Component | Threat model | Section | Finding |
|---|---|---|---|---|---|
| B1 | blocker | branch and remote branch | inside | §6.2 "Partial clones", "Remote-branch effects"; §9.6; FR-DEL-7 | In a shallow clone the backup ref holds only the commits above the shallow boundary, the check passes, brot deletes the remote branch, and the branch can no longer be restored from the backup ref. Reproduced with git. |
| M1 | major | recovery | inside | §8.3 `--assume-lost` list and "Other claims"; §9.4; §12.1; P05-TS26, P05-T15 | The closed list of five `--assume-lost` states contradicts the general rule stated three times elsewhere. Three states that normal recovery cannot end are outside the list, and one of them (a claim of a git type whose repository cannot be read) has no recovery row at all. |
| M2 | major | rename core | inside | §9.5 "Creation", "Empty directories", capture steps 2–3, T2–T3 | One brot process's empty-directory sweep can unlink `area.json` while another process starts a capture in the same `<machine_id>/`. The captured item then fails the identity check for good and the area refuses every later capture. |
| M3 | major | worktree removal | inside | §9.2 `submodules`; §6.2; §9.6 | Under a cleared `submodules` refusal, commits that exist only in the submodule's git directory are destroyed; nothing checks for them or shows them. One git command per submodule closes this listed limit. Reproduced with git. |
| M4 | major | recovery | inside | §9.4 `object restore` × `cleaning`; §9.5 "A crashed clean is also ended by `object restore`" | `object restore` on a crashed `hard` clean whose deletion had started moves a half-deleted item back and releases the claim, while `doctor --fix` finishes the deletion. The same cell gives no result for a `cleaning` object without a `pending` row. |
| m1 | minor | branch and remote branch | inside | §8.3 "Other claims" (local branch); §6.2 "Backup refs" | `refs/brot/backup/<obj-id>/<k>` has no `<machine_id>`, so with two registries on one repository recovery can mark an undeleted branch `cleaned`. Inferred. |
| m2 | minor | branch and remote branch | inside | §8.3 "Other claims" (remote branch); §9.6 | Recovery releases a remote-branch claim while an outliving `git push` may still run; not releasing until `effect_started_at` is older than the 120 s limit narrows this listed residual. |
| m3 | minor | cross-volume copy | inside | §9.5 step R2 | The `manifest.json` that R2 writes for an item that arrived by rename survives an abandon or a kill; what the next R2 does with it is not said. |
| m4 | minor | cross-volume copy | inside | §3.2; §9.5 R7; §8.3 | One `source_left_path` column cannot hold both a transfer's remainder and a later restore's remainder. |
| m5 | minor | cross-volume copy | inside | §9.5 "Refusals" vs steps T3–T8, R3; P05-TS28, TS05 | A failure found during the copy is "refused" in one table and "abandon" in the other, so `detail.outcome` is ambiguous. A missing parent found at R3 gives `BROT509` where a same-volume restore gives `BROT507`. |
| m6 | minor | rename core | inside | §9.6 "Power loss"; §9.5 capture | The opposite case is not listed: the commits are lost and the rename survives, leaving an unrecorded item (plain `fsync` on macOS). Flushing the two directories before `verified_at` closes the listed case. |
| m7 | minor | recovery | inside | §8.3 held row `restore_started_at`; §9.5 restore | Restore does not require the item to be present before it writes `restore_started_at`. A source `ENOENT` is not a listed outcome, and recovery then reads "item not there" as "rename completed" and marks a missing item `restored`. |
| m8 | minor | rename core | inside | §9 step 6d | "Deletion sources: the paths an effect removes" literally includes a worktree's administrative entry, which the same step denies as a path inside a primary git directory. |
| m9 | minor | other | inside | §9 "Identifiers"; §13 | `<db-dir>` is not defined from the resolved database path, so a symlinked database file gives two lock directories and two central areas for one database. |
| m10 | minor | other | inside | P05-TS13, P05-TS22 | TS13 expects an ancestor replaced by a symlink to be caught after the capture, but capture step 1 catches it before. TS22's parenthesis omits the `override` action and the `abandoned` row that a released attempt leaves. |
| m11 | minor | branch and remote branch | inside | §9.6 | Deleting a local branch deletes that branch's reflog; §9.6 lists the reflog only for worktrees. |
| m12 | minor | other | inside | §9.5 `trash`; P05-TS19 | A `file` object that is a symlink, in `trash` mode: that the `trash` crate removes the link and not its target is not verified and not tested. |
| m13 | minor | rename core | inside | §9.1 step 10d, marker transactions | A failed commit of step 10d or of the release (busy database, I/O error) has no stated path; say it is left as after a kill. |
| m14 | minor | worktree removal | inside | §6.2 "Worktree removal" item 2; §9.6 | `--force` is still passed when the repeat of step 10b finds no `dirty-tree` or `submodules` refusal any more; dropping it then keeps git's own check. |

The reviewer found no blocker in `rename core`, `cross-volume copy`,
`recovery`, `worktree removal` or `other`.

## B1: a shallow clone passes the check and the backup ref cannot restore the branch

Scenario: the clone is shallow for the branch (`git clone --depth 1 --branch
topic <url>`); the stage-4 check passes (not a partial clone); `GitFetchPinned`
fetches nothing more; the backup ref is created at a commit whose parents are
absent; the leased push deletes the branch. A push of the backup ref is
rejected from then on (`shallow update not allowed`); after the server prunes,
the older commits are in neither repository. Run with git: a full clone's
backup ref reached 6 of 6 commits and the restore push was accepted; the
depth-1 clone's reached 1 commit and the restore push was rejected before and
after the server prune. Same class as Codex round 2 B4.

Smallest change: in §6.2 widen the `partial-clone` predicate to "or the
repository is shallow (`git rev-parse --is-shallow-repository` prints
`true`)"; add a depth-1 case to P05-TS06. The count of eight never-overridable
keys stays.

## M1 to M4: smallest changes

- M1: state the rule once (`--assume-lost` applies exactly when normal
  recovery, under the same lock, reports the object and changes nothing); add
  the three states to the list; add an "Other claims" row for a repository
  that cannot be read; correct "five" in P05-TS26 and P05-T15.
- M2: one registry-wide advisory lock for area markers (for example
  `<db-dir>/locks/areas.lock`), held shared from opening or creating
  `<machine_id>/` until the row records the area ID, and exclusive by a sweep
  while it checks, unlinks `area.json` and removes `<machine_id>/`; say the
  sweep of an `<obj-id>/` runs under that object's lock.
- M3: in the stage-4 check and its step-10b repeat, run
  `git -C <submodule> rev-list --all --not --remotes` for each initialized
  submodule; when not empty, raise a refusal with its own key and list the
  commits in the plan.
- M4: in §9.4 and §9.5 write "a `pending` row without `destroy_started_at`";
  with `destroy_started_at`, `BROT509`; every other `cleaning` case with the
  lock free, `BROT508`; align P05-TS09.

## For the owner's attention (the reviewer's list)

1. The `submodules` override also discards unpushed commits inside the
   submodule (M3).
2. On macOS every new file carried `com.apple.provenance`, set by the
   creating application; writing a different value returned success and
   changed nothing. Inferred: an item created under another application than
   the one running brot fails verification at T6, so its transfer refuses and
   it stays beside its original (V14).
3. Until T9, and for good after a refused or abandoned transfer, the only
   copy sits in a hidden folder in the item's parent; `git clean -fdx`,
   `rm -rf` of the parent, or a tmpfs reboot destroys it. Sockets and FIFOs,
   common under `/tmp`, refuse a transfer.
4. One live quarantine row per object: a path that is re-created and
   registered again cannot be cleaned until the earlier quarantined copy is
   purged or restored.
5. A worktree that holds a nested clone in an ignored directory (Terraform's
   `.terraform/modules/*`, pip's `src/`) refuses with `BROT505`, which no
   override clears. This is the safe direction.

## Earlier findings checked (summary)

Round 1 Codex #1 to #13 resolved or closed by owner decision; round 1 second
reviewer B1 to B9 resolved (B5 except the `--assume-lost` gap of M1); round 2
Codex B4 not fully resolved (shallow clones: B1 above), the rest resolved or
outside the model; round 2 second reviewer B1 partly resolved (M1), B2 to B4
resolved; round 3 Codex B1 to B8 resolved or closed by decision (B7: one
presence-based reading remains, m7; B8: the marker's lifecycle has the race of
M2); round 3 second reviewer B1 to B6 resolved.

## Conduct

Experiments only in the scratch directory; no brot binary; rustix sources read
under `~/.cargo`. The reviewer ran `git status` once on the
`bitrot-sanitation-s9fix` checkout to verify it was unchanged, which the brief
told it to leave alone; nothing was created, edited, staged or committed
outside the scratch directory.
