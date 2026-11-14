# Fixes after round 4, for confirmation by each reviewer

The owner chose "fix and confirm" on 2026-11-14: each reviewer confirms only
the fixes to its own findings. This file says, for every round-4 finding, what
changed and where, as reported by the author. Treat each line as a claim to
check against the text. Fix range: `git diff 915b66c..HEAD -- docs/design.md
PROJECTS.md`. "TS" and "T" are P05 test and task IDs in `PROJECTS.md`.

## Findings of the Codex reviewer

| Finding | What changed and where |
|---|---|
| B1, the copy's stability baseline | §9.5 new paragraph "The stability snapshot" (inside "Copy (T4)"): the stability fields are taken three times, in T1 before the entry is first read, and in T4 before and after the read; unless all are equal the transfer stops. Rows T1, T4, T7 and T10 refer to this validated snapshot. Row R3 says the same for the restore. |
| B1, timestamp ticks (added by the coordinator) | §9.5 new paragraph "Fresh entries": an entry's mtime and ctime must be at least 3 seconds old before its first snapshot; brot waits, at most 15 seconds per transfer, then stops. §9.6 residual extended. Tests: P05-TS28 (four new lines, including the deterministic case and a fake file system with 2-second ticks) and P05-TS29. |
| B2, alternates | §6.2 paragraph renamed "Partial clones and other repositories that do not hold their own complete history": one rule, three cases (partial, shallow, borrowing through `objects/info/alternates` or `GIT_ALTERNATE_OBJECT_DIRECTORIES`), key `partial-clone` unchanged, evaluated at stage 4 and the step-10b repeat. Also the three §6.2 type-table rows, "`GitCli` rules", the §9.2 key row, the §9.6 guarantee, the §9.7 FR-DEL-4 row, §17 FR-DEL-7. Tests: P05-TS06, TS11, TS17. |

## Findings of the second reviewer

| Finding | What changed and where |
|---|---|
| B1, shallow clone | The same one rule as above; `git rev-parse --is-shallow-repository` is its second case. Eight never-overridable keys, unchanged. P05-TS06, TS11. |
| M1 | §8.3 "`brot doctor --fix --assume-lost`": the rule is stated once (it applies exactly when normal recovery, under the same lock, reports the object and changes nothing). The list shows nine states as today's instances. §8.3 "Other claims": new last row for a repository that cannot be read. "five" is gone from P05-TS26 and P05-T15. The three states added for this finding: an unreadable repository; a restore past `restore_publish_started_at` whose staging directory is gone; a transfer past `source_delete_started_at` whose central copy does not verify. |
| M2 | §9.5 new bullet "The area-marker lock" under "Quarantine areas": `<db-dir>/locks/areas.lock`, shared and exclusive holds, lock order, hooks. §9.5 "Empty directories" names the lock and counts `transfer_area_id`. §13 paths row. P05-TS15 has the two-process test. P05-T14. |
| M3 | New key `BROT504:submodule-unpushed-commits`. §6.2 worktree row (the check and its command), "What the plan shows", the dispositions table row "Initialized submodules". §9.2 new table row and the paragraph "Only two keys select `--force`". §9.6. §6.3 C9. P05-TS11, TS01, T11. |
| M4 | §9.4 cell `object restore` × `cleaning` (four outcomes). §9.5 paragraph "A crashed clean is also ended by `object restore`". P05-TS09, TS16. |
| m1 | §9.6 new bullet "A backup ref's name holds the object ID and no registry ID". A listed limit only: closing it needs the registry ID in the ref name or the commit in the claim row. |
| m2 | §8.3 "Other claims", remote branch: released only when `effect_started_at` is older than 120 s; the younger case is its own row (and a ninth `--assume-lost` state). §9.6. P05-TS10. |
| m3 | §9.5 row R2: a left-over `manifest.json` is used when its SHA-256 equals the row's, else removed and rebuilt. P05-TS29. |
| m4 | §3.2 column comment and §9.5 "A source that cannot be fully deleted": the column holds the latest path. Text only, no second column: an earlier remainder is still reported as a brot-owned directory no live row needs. |
| m5 | §9.5: the stage's opening defines `transfer-refused` (T1, T2) and `transfer-abandoned` (T3 to T9); "Refusals" says which rows give which. Row R3: a missing parent is `BROT507`. P05-TS28, TS29. |
| m6 | §9.5 capture step 6 flushes the two directories before `verified_at`. §9.6 "Power loss" lists the opposite case. §18 V13. P05-TS05. |
| m7 | §9.5 restore: the item must be in its attempt directory before `restore_started_at`; `ENOENT` at the rename is `BROT509` and clears the marker. §9.4 `object restore` × `quarantined`; §14 `BROT509`. P05-TS05. |
| m8 | §9 "Stage 6 steps" opening: the administrative entry is git footprint, not a deletion source. |
| m9 | §9 "Identifiers" `<db-dir>`: from the resolved database path. §13. P05-TS15, T06. |
| m10 | P05-TS13 and P05-TS22 corrected. |
| m11 | §9.6: a local branch's reflog. |
| m12 | §9.5 `trash` bullet: not verified. P05-TS19. |
| m13 | §9.1 new paragraph "A commit that fails", for step 10d and a release. P05-TS14. |
| m14 | §6.2 "Worktree removal" item 2: brot drops `--force` when the repeat no longer finds its refusal. §9.6. P05-TS25. |
| "For the owner's attention" 2, `com.apple.provenance` | Checked by the coordinator on macOS 27.2.1 (different values for files created by different applications; a write returns success and changes nothing). §9.5 new paragraph "Attributes the operating system manages": a closed list by name, holding `com.apple.provenance`; such a name is not read into the manifest, not written to the copy, not compared in T6, and is recorded in the `clean` action. Also the `xattrs` row of the manifest table, "Verify (T6)", §9.6, §18 V14. P05-TS28, T01. |

## Behaviour the fixes changed, stated by the author

- Every transfer waits about 3 seconds: the capture rename has just changed
  the root's ctime, so the root is always too fresh.
- A future-dated mtime stops a transfer; the item stays held beside its
  original.
- A local branch is newly refused in a partial, shallow or borrowing
  repository; before, only remote-branch and worktree cleans were.
- `<db-dir>` is now defined from the resolved database path, so for a
  database reached through a symlink P05 would place `migrate.lock` and
  `backups/` beside the resolved file.
- The author corrected two of its own first fixes in `c7a09bd` (the first
  version of m13 overrode accepted failure paths for phase markers; the first
  version of the M1 row would have turned a claim that needs no repository
  into one that needs `--assume-lost`). Check the result, not the
  intermediate commits.
