# Resolution map for the design §9 reviews (P05-T00), revision 3

This file maps every finding of the three review rounds to its disposition in revision 3 of `docs/design.md`, and to the `PROJECTS.md` P05 test that would catch a violation. It replaces the round-1 and round-2 maps: several of their resolutions (worktree capture and repair, lock inheritance, URL normalization, the mount-root column, "quarantine never copies") were removed in revision 3.

Sources. The review reports and the triage notes of 2026-11-14. The reports and triages of rounds 1 to 3 and the prototype notes are in this folder. The round-4 reports (`2026-11-14-s9-codex-round4.md`, `2026-11-14-s9-claude-round4.md`) and the round-4 triage are in this folder too. The two reports of the first confirmation pass (`2026-11-14-s9-codex-round4-confirm.md`, `2026-11-14-s9-claude-round4-confirm.md`) are added to this folder by the coordinator. The round-4 findings and their fixes are in the sections "Round 4" below, and the findings of the first confirmation pass in the sections "First confirmation pass".

Labels. "Codex" is the first reviewer; "second reviewer" is the Claude reviewer (finding IDs `B`, `M`, `m`). Stage and step labels follow the design: stages 1–10, steps such as `6d` and `10c`; T1–T11 are the steps of the transfer and R1–R8 those of the restore across volumes (§9.5).

A disposition is one of:
- **resolved**: the text now prevents it;
- **owner decision**: the owner decided the question on 2026-11-14 (design §9.0); such a finding is closed by that decision and is not open for round 4;
- **residual**: it remains, inside the threat model, and is listed in §9.6 with its reason;
- **out of scope**: outside the threat model of §9.0, and listed in §9.6.

## Owner decisions of 2026-11-14

| ID | Decision | Findings it closes |
|---|---|---|
| D-A | The threat model of design §9.0: a crash or kill at any point, several brot processes, and ordinary concurrent work are in scope; a program that deliberately races brot's checks, and a hostile local user, are not | Codex round 2 B6 (repointing a remote after the last check) |
| D-B | A worktree is deleted with `git worktree remove` after the checks, and is never quarantined. Files git ignores are deleted with it. Accepted losses: ignored files, the worktree's own reflog, a commit made on a detached HEAD after the backup ref was written | Codex round 1 #10 (declined); Codex round 2 B3; Codex round 3 B1, B2, M1; second reviewer round 1 B4 (ignored files); second reviewer round 3 B5, M1, M2 |
| D-C | A cross-volume quarantine is copy, verify, delete (FR-DEL-14 as written) | Codex round 1 #3, #4; second reviewer round 1 B5 |
| D-D | An override clears only named refusals; eight keys are never overridable; `--force-agent` requires `--reason`, a human `--force` does not | second reviewer round 1 B3; Codex round 1 #18 (declined) |
| D-E | Every quarantined item has a record file beside it | — |

## Round 1, Codex (`2026-11-14-s9-codex.md`)

| # | Severity | Finding | Disposition in revision 3 | Where | Test |
|---|---|---|---|---|---|
| 1 | blocker | Re-`lstat` does not bind the delete to the checked object; mount points; new entries | resolved: identity and walk manifest (6a), mount test on every entry (6c), re-walk (10b), capture into a brot-owned place then verify, move back on a mismatch; `hard` deletes from the quarantine area only | §9 steps 6a, 6c, 10b, 10c; §9.5 | TS03, TS13 |
| 2 | blocker | Restore can overwrite a newly occupied destination | resolved: restore publishes with one exclusive rename; `EEXIST` (a dangling symlink included) is `BROT507`; no fallback | §9.5 "Exclusive rename", "Restore and purge" | TS05, TS29 |
| 3 | blocker | Cross-volume verification expires before the source is deleted | resolved, with a stated residual: the second walk of the source (T7) and the comparison before each `unlinkat` (T10); any difference keeps the source as the item; the same two checks guard a restore (R4, R7). Residual: a write after an entry's last comparison | §9.5 "The transfer", "Source stability"; §9.6 | TS28, TS29 |
| 4 | blocker | Cross-volume recovery has no durable evidence; metadata fidelity | resolved: a complete manifest written and flushed before any content (T1–T3), its digest in the row, flush (T5), verification by re-reading (T6), the marker `source_delete_started_at` committed with `PRAGMA fullfsync` before the first deletion (T9), refusal where the copy cannot carry a field of the manifest. What the manifest does not cover (a macOS access-control list, the layout of a sparse file) is listed in §9.6 | §9.5 "The transfer manifest", "Refusals", "Flush", "The marker is as durable as the copy"; §8.3 "Rows in `held`" | TS28, TS29 |
| 5 | blocker | Cleaning a parent bypasses a registered child's protections; overlapping claims | resolved: step 6e (any contained object refuses; objects found by identity and by repository), step 10a items 1 and 2, the claim group for same-path objects | §9 steps 6e, 10a | TS12, TS09 |
| 6 | blocker | `doctor --fix` can release a live cleaner's claim | resolved: per-object lock held by the brot process from 10a to 10e; recovery takes it first; 10d requires the claim rows | §9 step 10a; §8.3 "Lock first" | TS15, TS14 |
| 7 | blocker | Restore and purge are not mutually exclusive; no crash recovery for them; unavailable volumes | resolved: the same lock; `destroy_started_at` before a purge deletes, `restore_started_at` before a restore renames; one recovery row per phase; a directory is used only after the identity check | §9.5; §8.3 "Rows in `held`" | TS05, TS10, TS15 |
| 8 | blocker | Local branch delete is not leased to the backed-up commit | resolved: one `git update-ref --stdin` transaction creates the backup ref and deletes the branch at the checked SHA; `checked-out` refusal | §6.2 "Ref transactions" | TS17 |
| 9 | blocker | Git effects are not pinned to the recorded remote; fetch pruning | resolved: exactly one push URL; both effective URLs equal the recorded ones as strings (stage 4 and step 10b); the fetch takes one refspec with `--refmap=` and no pruning; `GitCli` clears repository-selection variables | §6.2 "Remote URLs", "Remote-branch effects", "`GitCli` rules" | TS06, TS23 |
| 10 | blocker | Ignored worktree files are destroyed without an override | **owner decision D-B: declined.** Files git ignores are not on the remote and are deleted with the worktree. The plan lists them, in the dry run and in the real run | §6.2 "What the plan shows", dispositions table; §9.6 "Losses the owner accepted" | TS11, TS27 |
| 11 | blocker | A stale remote-tracking ref passes the "commits are on a remote" check | resolved: the worktree's HEAD is always pinned under a backup ref before the removal; §9.6 states the check's limit | §6.2 "Backup refs"; §9.6 | TS11 |
| 12 | blocker | A second cleanup overwrites the first backup ref | resolved: `refs/brot/backup/<obj-id>/<k>`, one immutable ref per attempt, created only if absent | §6.2 "Backup refs"; §9.7 | TS06 |
| 13 | blocker | "Any status → gone" erases `keep` | resolved: existence never overrides intent | §2; §8.3 step 1; §9.4 | TS18 |
| 14 | major | `--dry-run` still writes | resolved: read-only database open, `BROT501` on a schema behind, no fetch before stage 8, `GIT_OPTIONAL_LOCKS=0` | §9.3 | TS08 |
| 15 | major | Fresh status omits type checks | resolved: step 2e | §9 step 2e | TS04 |
| 16 | major | Checks and git primitives accept different conditions | resolved: `update-ref` matches brot's predicate; `locked` is not overridable; `dirty-tree` and `submodules` select the one `--force` git needs; C9 | §6.2; §9.2; §6.3 C9 | TS01, TS02, TS11 |
| 17 | major | C7 cannot hold for a PR | resolved: per-type postconditions | §6.3 C7 | TS01 |
| 18 | major | A human `--force` has no reason source | **owner decision D-D: declined.** A human needs no reason; the override is logged with the session, the trust level and an empty reason | §9.2 | TS07 |
| 19 | minor | Codes, footprint and stage numbers disagree | resolved: `BROT402` for `--force` without a TTY; `BROT509` at step 10b; effects keep their domain codes; the deny list applies to deletion sources; one numbering scheme | §9.1; §9.2; §14 | TS07, TS13, TS14 |

## Round 1, second reviewer (`2026-11-14-s9-claude.md`)

| # | Severity | Finding | Disposition in revision 3 | Where | Test |
|---|---|---|---|---|---|
| B1 | blocker | Contained registered objects bypass every gate | resolved: step 6e; a linked worktree in a `file`/`directory` plan is `BROT505` (6d); from P05 registration refuses a type that contradicts the disk | §9 steps 6d, 6e; §9.4 | TS12, TS03 |
| B2 | blocker | `cleaning` cannot be left after an ordinary failure; check passes where the effect fails; remote recovery | resolved: `clean_claims` holds the prior status; one release path; signals; the checks agree with the effects (C9); a remote branch already deleted finishes as `cleaned`; recovery from recorded evidence | §3.2; §9 stage 10; §8.3 "Other claims"; §6.2 | TS14, TS10, TS02, TS06, TS17 |
| B3 | blocker | One override flag clears every refusal and selects `--force` | owner decision D-D: `--override <key>`; `--force` only for a cleared `dirty-tree` or `submodules` | §9.2; §9.7 | TS07 |
| B4 | blocker | Worktree removal deletes files the check never saw | (a) ignored files: owner decision D-B, accepted loss, listed in the plan. (b) a file created after the check: the command carries `-c status.showUntrackedFiles=all`, so git itself refuses it; step 10b re-runs the check and the walk. (c) hidden index entries: refusal `hidden-changes` | §6.2 dispositions table; §9 step 10b | TS11, TS25, TS27 |
| B5 | blocker | Cross-volume quarantine recovery is not loss-free and dead-ends | resolved: the transfer's two markers and its two recovery rows need no human; the manifest covers the entry set, symlink text and directories; special files refuse; Ctrl-C, a full disk and a verify mismatch all take "Abandon" | §9.5 "The transfer"; §8.3 "Rows in `held`" | TS28, TS29 |
| B6 | blocker | `doctor --fix` cannot tell a crashed claim from a live one | resolved: the lock; 10d's preconditions; the claiming session in the claim row | §9 step 10a; §8.3 | TS15 |
| B7 | blocker | Restore overwrites a new occupant; restore and purge have no crash states | resolved: exclusive rename; `restore_started_at`, `restore_publish_started_at`, `destroy_started_at`; the identity check instead of a containment test | §9.5; §8.3 "Rows in `held`" | TS05, TS10, TS29 |
| B8 | blocker | Remote URL not re-verified; backup ref overwritten; unpinned fetch | resolved: `remote-url` (not overridable, re-checked at step 10b); per-attempt backup refs; `GitFetchPinned` in step 10c | §6.2 | TS06 |
| B9 | blocker | Mount points; unresolved deny entries; database, config and `.git` unprotected | resolved: steps 6c and 6d; §13 | §9 steps 6c, 6d; §13 | TS03 |
| M1 | major | Commands against `cleaning` and `quarantined` objects are undefined | resolved: the status-by-command table | §9.4 | TS16, TS09 |
| M2 | major | Stage 2 freshness gaps | resolved: steps 2a–2g | §9 stage 2 | TS04 |
| M3 | major | `--dry-run` writes in four cases and prompts at a TTY | resolved | §9.3; stage 8 before stage 9 | TS08 |
| M4 | major | A project config can weaken deletion | resolved: `hard`, `quarantine-retention`, `evaluate.triggers` and `deny.unprotect` are rejected in a project file | §13 | TS19, TS05 |
| 1–12 | minor | Twelve consistency items | resolved as in revision 2; `<n>` is the quarantine row ID and `<k>` the backup-ref attempt | §9 "Identifiers"; §9.1; §9.2; §6.3 C4; §6.2 "`GitCli` rules" | TS04, TS07, TS13, TS20, TS23, TS24 |

## Round 2, Codex (`2026-11-14-s9-codex-round2.md`)

| # | Severity | Finding | Disposition in revision 3 | Where | Test |
|---|---|---|---|---|---|
| B1 | blocker | The pinned fetch follows `remote.<name>.fetch` mappings | resolved: `--refmap=`; observed by remote name with hostile configuration | §6.2 "Remote-branch effects" | TS06 |
| B2 | blocker | Two databases share a quarantine wrapper; `hard` and purge delete the whole wrapper | resolved: `<area>/<machine_id>/<obj-id>/<n>/`, exclusive attempt directories, component validation, payload-only deletion, the attempt token | §9.5 "Quarantine areas", "Identity check" | TS05 |
| B3 | blocker | Worktree removal is detached from the approved files and HEAD | owner decision D-B, with one disposition per case: a commit on the branch survives because the branch is never deleted; a detached HEAD is under a backup ref, and a commit made after that ref is an accepted loss; an untracked or modified file created later makes git refuse; an ignored file is an accepted loss | §6.2 dispositions table; §9.6 | TS25, TS27 |
| B4 | blocker | In a partial clone the backup ref can lack blobs | resolved: refusal `partial-clone`, not overridable | §6.2 "Partial clones" | TS06, TS11 |
| B5 | blocker | `update-ref` follows a symbolic ref | resolved: `option no-deref`; refusal `symbolic-ref` | §6.2 "Symbolic refs" | TS17 |
| B6 | blocker | The remote is addressed by name after its last check | out of scope (D-A): the URLs are compared at step 10b, immediately before the fetch; repointing a remote between that step and the push is a deliberate race. Addressing the remote by a URL value, the round-2 answer, made git rewrite the URL twice (Codex round 3 B5) and was removed | §6.2 "Remote-branch effects"; §9.6 | TS06 |
| B7 | blocker | Deny entries are not fully resolved | resolved: written and fully resolved form | §9 step 6d; §13 | TS03 |
| B8 | blocker | A same-device bind mount passes the `st_dev` test | resolved: mount table and, on Linux, mount ID, for every entry, repeated during every traversal that deletes or copies | §9 step 6c | TS03, TS05 |
| B9 | blocker | Recovery promotes an unverified capture to `held` | resolved: only a row with `verified_at` becomes `held`; an unverified capture is moved back and never purged | §9.5 "Capture, then verify"; §8.3 "Captures" | TS10, TS13 |
| B10 | blocker | A free lock does not prove a destructive child has stopped | resolved without lock inheritance (which round 3 showed can hold the lock forever): the marker `effect_started_at`; recovery never releases a worktree claim while git still lists the worktree; every child has a time limit and is killed by process group. Residual: a `git push` that outlives brot | §6.2 "`GitCli` rules"; §8.3 "Other claims"; §9.6 | TS10, TS15, TS23 |
| B11 | blocker | A crash before the quarantine area exists leaves a permanent claim | resolved: a `pending` row without `capture_started_at` is released without reading any path | §8.3 "Captures" | TS10 |
| M1 | major | A read-only SQLite open can create `-wal` and `-shm` | resolved: the promise is stated for registry contents; the sidecars are not counted | §9.3 | TS08 |
| M2 | major | Local git calls can lazily fetch | resolved: `GIT_NO_LAZY_FETCH=1` | §6.2 "`GitCli` rules" | TS08, TS21, TS23 |
| M3 | major | A crash after restore or purge commits leaves empty directories | resolved: the empty-directory sweep runs in `doctor --fix` too | §9.5 "Empty directories"; §8.3 | TS10, TS05 |
| C1–C3 | minor | C4 forbids paths the effects touch; contradictory no-claim rules; a wrong code in TS06 | resolved: C4 lists every rename, removal and creation; one missing-rows table; TS06 rewritten | §6.3 C4; §8.3 "Missing rows" | TS01, TS14, TS06 |

## Round 2, second reviewer (`2026-11-14-s9-claude-round2.md`)

| # | Severity | Finding | Disposition in revision 3 | Where | Test |
|---|---|---|---|---|---|
| B1 | blocker | "Evidence unavailable" never ends | resolved: the common cases need no evidence (a row without `capture_started_at` is released); evidence is the area ID, not a mount path; `--assume-lost` ends what remains | §8.3; §9.5 "Identity check" | TS10, TS26 |
| B2 | blocker | A paused rebase passes; the autostash is destroyed | resolved: refusal `operation-in-progress`, not overridable | §6.2; §9.2 | TS11 |
| B3 | blocker | A short-name push deletes a same-named tag | resolved: the full-ref push | §6.2 "Remote-branch effects"; §9.7 | TS06 |
| B4 | blocker | Same-device bind mount | as Codex round 2 B8 | §9 step 6c | TS03 |
| M1 | major | Rename changes the root's ctime | resolved: excluded after the capture | §9.5 "Capture, then verify" | TS13 |
| M2 | major | Deny entries use the wrong function | as Codex round 2 B7 | §9 step 6d | TS03 |
| M3 | major | A failure between the capture and its verification releases with the item moved | resolved: move back; recovery row for an unverified capture | §9 step 10c; §8.3 "Captures" | TS13, TS10 |
| M4 | major | The lock directory is not tied to the database | resolved: `<db-dir>/locks/` | §9 step 10a; §13 | TS15 |
| M5 | major | Children-first dead-ends; leftover directories; same-path deadlock | resolved: exception 1 with its three conditions; `quarantine purge <id>`; the sweep on every exit path; exception 2 with the claim group. A child's item on another volume now moves to the central area, so cleaning its parent no longer needs a purge | §9 step 6e; §9.5 | TS12, TS05 |
| M6 | major | Step 6e matches stored strings | resolved: matching by `(st_dev, st_ino)` and by path | §9 step 6e | TS12 |
| M7 | major | Purge revives an object without a registration | resolved: `cleaned` unless a registration arrived after `moved_at` | §9.5 purge | TS05 |
| M8 | major | `checked-out` misses a rebase in another worktree | resolved | §6.2 local branch | TS17 |
| M9 | major | A nested linked worktree in a worktree plan | resolved: step 6d applies to every plan | §9 step 6d | TS03 |
| M10 | major | `hidden-changes` refuses sparse checkouts; `remote-url` refuses `pushInsteadOf` | resolved: `skip-worktree` counts only for a path on disk; the push URL is recorded at registration and compared exactly, so an existing rewrite passes | §6.2 | TS11, TS06 |
| M11 | major | The fetch recurses into submodules; the tracking ref survives in a single-branch clone | resolved: `--no-recurse-submodules`; the tracking ref is deleted where the push left it | §6.2 "Remote-branch effects" | TS06 |
| M12 | major | `doctor --fix` marks objects on an unmounted volume `gone` | resolved (code fix in P03) | §8.3 step 1; §2 | TS18 |
| m1–m15 | minor | Fifteen consistency items | resolved. Changed since revision 2: m11, the `EXDEV` fallback, repeats the capture in the beside-item area; m14, the stale-entry plan, requires the path to be absent | §9.5; §6.2 "Stale entry" | TS05, TS25 |

## Round 3, Codex (`2026-11-14-s9-codex-round3.md`)

| # | Severity | Finding | Disposition in revision 3 | Where | Test |
|---|---|---|---|---|---|
| B1 | blocker | Ordinary work can create an unretained worktree HEAD, or an ignored file, after verification | owner decision D-B. A commit on a branch survives. A commit on a detached HEAD after the backup refs, and an ignored file, are accepted losses | §6.2 dispositions table; §9.6 | TS25, TS27 |
| B2 | blocker | Worktree removal and repair do not have the crash semantics the recovery table assumes | resolved: there is no capture and no repair. The outcome is read from `git worktree list`, not from the exit status; the point of no return is "git no longer lists the worktree"; a removal that failed partway ends `cleaned` with the leftover directory reported | §6.2 "Worktree removal" item 5; §8.3 "Other claims" | TS14, TS10, TS25 |
| B3 | blocker | A HEAD-only backup omits private worktree refs | resolved: each private ref is copied under `refs/brot/backup/<obj-id>/<k>.private/` in the same transaction. Residual: one created after step 10b | §6.2 "Backup refs", "Ref transactions" | TS11 |
| B4 | blocker | URL normalization identifies distinct repositories as equivalent | resolved: no normalization; exact string equality; an `ssh://` or scp-style user is kept | §6.2 "Remote URLs" | TS06 |
| B5 | blocker | Passing the validated URL value does not freeze git's routing | resolved: the remote is addressed by name, and the two query commands apply the user's rewrites once, as the transport does (observed with a chain of two rewrites) | §6.2 "Remote URLs", "Remote-branch effects" | TS06 |
| B6 | blocker | Same-path aliases stay writable while another object deletes their resource | resolved: the claim group; every member is `cleaning` | §9 step 10a; §3.2 `leader_id` | TS09, TS12 |
| B7 | blocker | "Original present, item absent" does not prove the capture never happened | resolved: phase markers. A row with `destroy_started_at` ends `cleaned` whatever is at the original path; no rule reads path presence alone | §8.3; §9 step 10c | TS10 |
| B8 | blocker | Recovery binds availability to a mount path, not to the recorded volume | resolved: the area ID in `area.json` and the attempt token in `record.json`. Residual: a byte-for-byte copy of an area passes | §9.5 "Identity check"; §9.6 | TS05, TS10 |
| M1 | major | `git worktree repair` has a repository-wide footprint | resolved: no repair is run | §6.2 | TS25 |
| M2 | major | The fetch permits maintenance writes | resolved: `--no-auto-maintenance`, `--no-write-commit-graph`, `--no-write-fetch-head` | §6.2 "Remote-branch effects" | TS06 |
| I1 | minor | Contradictory contract and test text | resolved: C4 lists every rename; the P05 list is rewritten with one expectation per line | §6.3 C4; `PROJECTS.md` | TS01 |

## Round 3, second reviewer (`2026-11-14-s9-claude-round3.md`)

| # | Severity | Finding | Disposition in revision 3 | Where | Test |
|---|---|---|---|---|---|
| B1 | blocker | Step 6e exception 1 trusts a status, not the path | resolved: three conditions, re-read in step 10a; a `gone` child that exists again refuses too | §9 steps 6e, 10a | TS12 |
| B2 | blocker | Step 6e dropped worktrees matched by repository | resolved: a `worktree` or `branch` object whose repository lies under a root is inside the set | §9 step 6e | TS12 |
| B3 | blocker | The stale-entry plan is not bound to "directory still absent" | resolved: the path must be absent at step 6a, at step 10b and immediately before the command; a stored `gone` worktree found present is corrected and refused | §6.2 "Stale entry"; §9 step 2b | TS04, TS25 |
| B4 | blocker | A daemon started by a git child keeps the inherited lock | resolved: no child inherits the lock; every call passes `-c core.fsmonitor=false -c gc.auto=0 -c maintenance.auto=false` and has a time limit | §6.2 "`GitCli` rules" | TS15, TS23 |
| B5 | blocker | Recovery releases a worktree claim without `git worktree repair` | owner decision D-B: no capture and no repair exist | §6.2 | — |
| B6 | blocker | `object restore` under a `cleaning` object's roots is not refused | resolved: restore refuses with `BROT508`, and a claim refuses over a started restore; same-path objects are claimed as one group | §9 step 10a; §9.5 restore; §9.4 | TS05, TS09 |
| M1 | major | The prune-window residual is mis-stated | resolved by D-B: the directory is never moved, so its administrative entry is never prunable | §6.2 | — |
| M2 | major | The `submodules` override can never succeed | resolved: the linked-worktree rule excludes a submodule (`commondir`); the key selects `--force`; no check runs in a moved tree | §9 step 6d; §9.2 | TS03, TS25 |
| M3 | major | `PROJECTS.md` contradicts the design in six places | resolved: the P05 list is rewritten | `PROJECTS.md` | — |
| M4 | major | `--assume-lost` accepts a healthy `held` row | resolved: five named states; anything else is `BROT503` | §8.3 | TS26 |
| M5 | major | `held`-row recovery reads path presence only | resolved: markers; a missing item is reported and the object is never made `active`; identity by area ID and token | §8.3 "Rows in `held`" | TS10 |
| M6 | major | The central quarantine area follows `XDG_DATA_HOME` | resolved: `<db-dir>/quarantine/` | §9.5; §13 | TS15 |
| M7 | major | A bind-mounted file passes the mount check | resolved: the test applies to every entry | §9 step 6c | TS03 |
| m1–m11 | minor | Eleven items | resolved. m1 no longer applies (nothing is verified in a moved worktree). m2: `--no-write-fetch-head`. m3: step 2a says it covers `git remote set-url`. m5: a move back that fails for any reason has a row. m6: the phase markers replace the need to store the mode on the quarantine row. m7: a `quarantined` same-path object is not exempt. m8: the three limits are in §9.6. m9: `.brot-quarantine-<uid>/`. m10: §4, §14 `BROT301`, the P05 deliverable. m11: step 2a for a path expected to be absent | §9; §6.2; §4; §14 | TS04, TS05, TS06 |
| — | outside the model | A directory created at a stale entry's path; credentials on argv; a replaced lock file; a copied database | listed in §9.6. Credentials no longer appear on argv: the remote is addressed by name | §9.6 | — |

## Round 4, Codex (`2026-11-14-s9-codex-round4.md`)

Round 4 reviewed `915b66c`. The owner chose "fix and confirm" on 2026-11-14: every finding below is fixed in the text, and each reviewer then checks only the fixes to its own findings.

| # | Severity | Finding | Fix | Where | Test |
|---|---|---|---|---|---|
| B1 | blocker | T4 recorded a source entry's metadata only after reading it, so a write through an already-open descriptor between the read and the record passed T7 and T10 | The stability fields are taken before the entry is first read (T1), and before and after the read in T4; unless all are equal the transfer stops. T7 and T10 compare against that validated snapshot. R3 does the same. Equal snapshots are blind to a write in the same timestamp tick as the entry's last change, so an entry's mtime and ctime must be at least 3 seconds old before its first snapshot; brot waits up to 15 seconds per transfer | §9.5 rows T1, T4, T7, T10; "The stability snapshot"; "Fresh entries"; row R3; §9.6 | TS28, TS29 |
| B2 | blocker | A repository that borrows objects through git alternates passes the checks; its backup ref does not keep the objects | One rule for the class, under the existing key `partial-clone`: a partial clone, a shallow clone, and a repository that borrows objects (`objects/info/alternates`, or `GIT_ALTERNATE_OBJECT_DIRECTORIES` set) refuse every clean that relies on a backup ref. Evaluated at stage 4 and at the step-10b repeat. The first confirmation pass found a hole in this fix; its partial-clone case is now a direct check ("First confirmation pass, Codex", below) | §6.2 "Partial clones and other repositories that do not hold their own complete history"; the three type-table rows; "`GitCli` rules"; §9.2; §9.6; §9.7; §17 FR-DEL-7 | TS06, TS11, TS17 |

## Round 4, second reviewer (`2026-11-14-s9-claude-round4.md`)

| # | Severity | Finding | Fix | Where | Test |
|---|---|---|---|---|---|
| B1 | blocker | In a shallow clone the backup ref holds only the commits above the shallow boundary | The same one rule as Codex B2: a shallow repository (`git rev-parse --is-shallow-repository` prints `true`) refuses under `partial-clone`. The count of eight never-overridable keys is unchanged | §6.2 "Partial clones and other repositories …" | TS06, TS11, TS17 |
| M1 | major | The closed list of five `--assume-lost` states contradicted the general rule; three stuck states were outside it, one with no recovery row | The rule is stated once: `--assume-lost` applies exactly when normal recovery, under the same lock, reports the object and changes nothing. The rule decides; the list shows the nine states it covers today. The three that were missing: a local-branch claim, or a worktree or remote-branch claim whose effect was started, whose repository cannot be read (new row in "Other claims"); a restore past `restore_publish_started_at` whose staging directory cannot be found or is not the row's; a transfer past `source_delete_started_at` whose central copy is not the row's or whose central area is unavailable. The ninth comes from m2 | §8.3 "`brot doctor --fix --assume-lost`", "Other claims" | TS10, TS26; T15 |
| M2 | major | A sweep can unlink `area.json` while another process starts a capture in the same `<machine_id>/` | A registry-wide advisory lock `<db-dir>/locks/areas.lock`: shared from opening or creating a `<machine_id>/` until the row records the area ID; exclusive, with `try_lock`, for the sweep that checks, unlinks the marker and removes the directory. The sweep condition counts `transfer_area_id` as well as `area_id`. An `<obj-id>/` is swept under that object's lock. Hooks take neither | §9.5 "The area-marker lock", "Empty directories"; §13 | TS15; T14 |
| M3 | major | Under a cleared `submodules`, commits that exist only in a submodule's git directory are destroyed unseen | A new overridable key `BROT504:submodule-unpushed-commits`, raised beside `submodules` when `git -C <submodule> rev-list --all --not --remotes` prints a commit, at stage 4 and at the step-10b repeat. The plan lists the commits. It selects no `--force` of its own and is cleared together with `submodules`. The first confirmation pass found that the stale-entry plan missed it; there it is now raised alone ("First confirmation pass, second reviewer", below) | §6.2 worktree row, "What the plan shows", dispositions table; §9.2; §9.6; §6.3 C9 | TS11, TS01; T11 |
| M4 | major | `object restore` and `doctor --fix` ended a crashed `hard` clean in opposite ways | On a `cleaning` object, restore acts only on a `pending` row without `destroy_started_at`; with it, `BROT509`; every other case with the lock free, `BROT508`; both name `doctor --fix` | §9.4 `object restore` × `cleaning`; §9.5 "A crashed clean is also ended by `object restore`" | TS09, TS16 |
| m1 | minor | Backup ref names carry no registry ID; after a kill, recovery can read another registry's ref as its own | Listed as a limit. No rule changed: closing it needs the registry ID in the ref name or the commit in the claim row, and neither is added here | §9.6 | — |
| m2 | minor | Recovery releases a remote-branch claim while an outliving `git push` may still run | Not released until `effect_started_at` is older than the push's 120 s limit; the younger state is reported and is one of the nine `--assume-lost` states | §8.3 "Other claims"; §9.6 | TS10 |
| m3 | minor | A `manifest.json` written by R2 survives an abandon or a kill | The next R2 uses it when its SHA-256 equals the row's `manifest_sha256`, and otherwise removes and rebuilds it | §9.5 row R2 | TS29 |
| m4 | minor | One `source_left_path` cannot hold a transfer's and a later restore's remainder | No column added. The column holds the latest path; an earlier remainder stays reported as a brot-owned directory that no live row needs | §3.2; §9.5 "A source that cannot be fully deleted" | — |
| m5 | minor | "Refused" and "abandon" for one failure; `BROT509` for a missing parent at R3 | `transfer-refused` means stopped in T1 or T2, `transfer-abandoned` means stopped in T3 to T9; the "Refusals" table says which rows give which. A missing parent at R3 is `BROT507` | §9.5 the stage's opening, "Refusals", row R3 | TS28, TS29 |
| m6 | minor | The opposite power-loss case was not listed | The two directories the capture rename changed are flushed before `verified_at`; the opposite case (a lost commit, a surviving rename) is listed. V13 now covers the directory flush of capture step 6 | §9.5 capture step 6; §9.6 "Power loss"; §18 V13 | TS05 |
| m7 | minor | Restore did not require the item to be present before writing `restore_started_at` | It does now; an `ENOENT` at the rename refuses with `BROT509` and clears the marker | §9.5 restore; §9.4 `object restore` × `quarantined`; §14 `BROT509` | TS05 |
| m8 | minor | "Deletion sources" literally included a worktree's administrative entry | Stated: what git removes inside the repository is git footprint, not a deletion source | §9 stage 6 opening | — |
| m9 | minor | `<db-dir>` was not defined from the resolved database path | It is taken from the path after `realpath`, final component followed; as built `migrate.lock` and `backups/` use the path as given, and P05 resolves it for them too | §9 "Identifiers"; §13 | TS15; T06 |
| m10 | minor | TS13 and TS22 did not match the design | TS13: an ancestor replaced by a symlink is caught by capture step 1. TS22: the parenthesis names the `override` action and the `abandoned` row | `PROJECTS.md` | TS13, TS22 |
| m11 | minor | A local branch's reflog was not listed | Listed | §9.6 | — |
| m12 | minor | `trash` of a symlink was not verified or tested | Stated as not verified; a test added | §9.5 `trash` | TS19 |
| m13 | minor | A failed commit of step 10d or of a release had no stated path | "A commit that fails": for step 10d and a release, the state is the one a kill at that point leaves. A phase marker that cannot be committed keeps the failure path its step already had | §9.1 | TS14 |
| m14 | minor | `--force` was still passed when the repeat of step 10b no longer found its refusal | brot drops `--force` then and runs the plain command | §6.2 "Worktree removal" item 2; §9.6 | TS25 |

## Round 4, coordinator check

| Finding | Fix | Where | Test |
|---|---|---|---|
| macOS sets `com.apple.provenance` itself and ignores writes, so an item created under another application could never pass T6 (open verification V14) | A short list of attributes, each given by name and starting with `com.apple.provenance`, is left out of the manifest and of the T6 comparison and recorded in the `clean` action. There is no general "could not set it" rule. The list grows only through the P05-T01 spike | §9.5 "Attributes the operating system manages", manifest table, "Verify (T6)", the stage's second rule; §9.6; §18 V14 | TS28; T01 |

## Observations made for the round-4 fixes

Run once on 2026-11-14 on macOS 27.2 (APFS) with Apple git 2.54.0, in scratch directories. Nothing was run on Linux.

| Claim | Result |
|---|---|
| A snapshot before and after the read catches the reviewer's write | With a descriptor opened beforehand, a write after the read changed mtime and ctime; the snapshot taken before the read differed from the one taken after. Size was unchanged |
| A shallow repository is detectable | `git rev-parse --is-shallow-repository` printed `true` in a `--depth 1` clone and `false` in a full clone |
| A borrowing repository is detectable | `git clone --shared` wrote the donor's object directory into `objects/info/alternates`; a full clone and a `--reference --dissociate` clone had no such entry; the file is the common directory's, so a linked worktree sees the same one |
| The submodule command prints nothing for a clean submodule | `git -C <submodule> rev-list --all --not --remotes` printed nothing right after `submodule update --init`, and printed the commit after a commit in the submodule. With the new gitlink committed in the superproject, the superproject's status was empty. The submodule's git directory was under the worktree's administrative entry |
| `com.apple.provenance` | A new file carried it; writing another value returned exit 0 and the listed value did not change |
| A directory can be flushed | `fcntl(F_FULLFSYNC)` and `fsync` on a directory descriptor both returned success, for the two directories of a rename |

Not tried: a filesystem with coarse timestamps (the rule for fresh entries); anything on Linux.

## Choices made in the round-4 fixes

- The first stability snapshot is taken in T1, not in T4. This also catches a `chmod` or attribute change between the manifest's read and the copy, which the reviewer's "before and after the read in T4" alone would not.
- The margin for fresh entries is 3 seconds and the waiting bound 15 seconds per transfer. Every transfer waits about 3 seconds once, because the capture rename has just changed the root's ctime.
- The one git rule also covers a local branch, as the fix brief says; before, a partial clone refused only remote-branch and worktree cleans.
- The new submodule key is named `submodule-unpushed-commits`.
- m2 adds a ninth `--assume-lost` state.
- The T6 allowance for an attribute on the destination that brot did not write is kept beside the named list.
- m1 and m4 are answered with text, not with a new column.

## First confirmation pass, Codex (`2026-11-14-s9-codex-round4-confirm.md`)

The first confirmation pass checked `ef951a2`. Codex closed both of its round-4 findings and found a new blocker in each fix. The owner chose one more fix-and-confirm pass with automatic endings on 2026-11-14 (`PROJECTS.md`, P05-T00). The second fix pass had one rule: every check fails closed, by testing the property directly or by allowing only what is known good.

| Fix checked | New problem | Disposition | Where | Test |
|---|---|---|---|---|
| B1, "Fresh entries" | The rule assumed that an entry's timestamps come from the clock brot reads, and that this clock does not move backward. On a file system stamped by a lagging server clock a fresh write looks old, and a same-size overwrite in the same tick passes T4, T6, T7 and T10. The design listed this as a residual and did not refuse it | **resolved.** The rule and the snapshots are unchanged. Their two assumptions are now enforced. The copy stage runs only when the volume of the source and the volume of the destination each have a file-system type on a closed list; the list holds what was observed (`apfs`), and every other type, and a type that cannot be read, refuses (`transfer-refused`; `BROT509` for a restore across volumes; the item stays `held`). The directory a copy is made in must be on the mount whose type was tested. brot compares the real-time clock with the monotonic clock at stated points; a step back of more than 0.5 seconds stops the transfer before T9 and stops the deletion after it. No content re-hash was added: the coordinator's test showed that a write behind the read position passes one | §9.5 "Where the copy stage runs", "A clock that moves backward", "Fresh entries", rows T1 and R2, "Refusals"; §9.4 `object restore` × `quarantined`; §9.6; §14 `BROT509`; §18 V16 | TS28, TS29; T01, T19 |
| B1, what remains | — | **owner decision** (2026-11-14): a write by a program that still holds a file open, landing between brot's last comparison of that entry and its deletion, is an accepted loss. No comparison can prove that a file is unchanged while another program has it open | §9.6 "Losses the owner accepted" | TS27 pins the behaviour |
| B2, the one rule | The rule looked for the signs of a partial clone. A filtered clone whose remote was removed and added again has no partial-clone setting, is not shallow and has no alternates, and still lacks blobs | **resolved.** The rule tests the property. For exactly the commits the backup refs will hold, `git -c core.commitGraph=false rev-list --objects --missing=error <commit>…` runs with `GIT_NO_LAZY_FETCH=1` and `GIT_NO_REPLACE_OBJECTS=1` and must exit 0; any other exit, or the time limit, refuses. The four tests run with every variable that `git rev-parse --local-env-vars` prints removed from the child's environment. It runs in the stage-4 check and its step-10b repeat, and for a remote branch in step 10c on the fetched tip, after the pinned fetch and before any backup ref or deletion. The shallow test and the alternates test stay, because the walk exits 0 on both; a grafts file refuses too. The configuration test stays as an early refusal only. Key `partial-clone`, the count of eight, unchanged | §6.2 "Partial clones and other repositories …" (rewritten), "Remote-branch effects" item 1, "`GitCli` rules"; §9.1 step 10c; §9.2; §9.6 | TS06, TS11, TS17; T16 |

## First confirmation pass, second reviewer (`2026-11-14-s9-claude-round4-confirm.md`)

The second reviewer closed 19 of 20 items and found a new blocker in the M3 fix, and seven minor points.

| # | Finding | Disposition | Where | Test |
|---|---|---|---|---|
| New problem in the M3 fix | The stale-entry plan (a worktree whose directory was removed by hand) asked four checks and said the directory checks had nothing to read. A commit that exists only in a submodule repository under `<common-dir>/worktrees/<entry>/modules/` was deleted with no refusal | **resolved.** A table gives everything under the administrative entry one disposition, each answered from the entry alone. Submodule repositories under `modules/`, nested ones included: the reviewer's command with `--git-dir` and an explicit `--work-tree`; a commit printed raises `submodule-unpushed-commits`, alone, with no `--force`. The entry's index and each submodule repository's index: `diff-index --cached`; staged and uncommitted content raises `dirty-tree`. HEAD and private refs: backup refs. An operation in progress and a lock: the existing refusals. A command that fails, and anything under `modules/` that brot cannot classify, stop the clean (`BROT103`) | §6.2 "Stale entry" and its table; §9.2 rows `dirty-tree` and `submodule-unpushed-commits`, "Only two keys select `--force`"; §6.3 C9; §9.6 | TS25, TS01, TS02 |
| The same, what remains | — | **owner decision**, as for a live worktree: the reflog and every other file of the entry are deleted with it. This is the one row of the table that does not refuse | §6.2 last row of the table; §9.6 | TS25 pins the behaviour |
| Minor 1 | The one git rule also refuses a worktree clean and a local-branch clean in a shallow clone | no change needed (the safe direction) | — | — |
| Minor 2 | "reports the object" should name the recovery tables | **resolved**: the rule names "Missing rows", "Captures", "Other claims" and "Rows in `held`" | §8.3 "`brot doctor --fix --assume-lost`" | TS26 |
| Minor 3 | No lock-order problem found | no change needed | — | — |
| Minor 4 | Say that the sweep lists `<machine_id>/` under the exclusive hold | **resolved** | §9.5 "The area-marker lock" | TS15 |
| Minor 5 | A sweep that loses `try_lock` leaves a beside-item area that holds only its marker | **residual**, stated: a later sweep removes it, and until then a clean of the parent refuses with `BROT505` | §9.5 "The area-marker lock" | — |
| Minor 6 | `rev-list --all --not --remotes` also prints a commit that the remote holds only under a tag | **resolved**: the test is described as "on no remote-tracking branch" everywhere | §6.2 worktree row, "What the plan shows", dispositions table; §9.2; §9.6; §6.3 C9 | TS11 |
| Minor 7 | The older P05-TS09 line listed `object restore` as `BROT508` without "lock held" | **resolved** | `PROJECTS.md` | TS09 |

## Observations made for the second fix pass

Run on 2026-11-14 on macOS 27.2 (APFS) with Apple git 2.54.0, in scratch directories. Nothing was run on Linux, on a network file system, or against brot, which does not exist yet.

| Claim | Result |
|---|---|
| The direct check tells a complete history from an incomplete one | `GIT_NO_LAZY_FETCH=1 GIT_NO_REPLACE_OBJECTS=1 git -c core.commitGraph=false rev-list --objects --missing=error <commit>` (first run without the `-c` option, then again with it and with the environment of the four tests) exited 0 on a full clone. It exited 128 (`fatal: missing blob object …`) on a `--filter=blob:none` clone: with its configuration intact, with its remote removed and added again (no partial-clone setting left), and after the pinned fetch. It exited 128 on a `--filter=tree:0` clone |
| A replace ref needs `GIT_NO_REPLACE_OBJECTS=1` | With a replace ref that swaps the tip for a commit with an empty tree, the walk exited 0 without the variable and 128 with it |
| The walk does not see a shallow boundary or borrowed objects | Exit 0 on a `--depth 1` clone and on a `git clone --shared` clone |
| The walk accepts every kind of object a private ref can point at | Several commits in one call, a tag, a tree and a blob were accepted |
| What the walk costs | 0.4 seconds for a synthetic history of 30,000 commits and 150,000 objects. Nothing larger was measured |
| git still honours `info/grafts` | With a graft that cuts a tip's parents, `git rev-list --count <tip>` printed 1 for a history of 4 commits, with a deprecation hint. The refusal itself was run by no one |
| Seen, not adopted: `GIT_SHALLOW_FILE=/dev/null` | With that variable the walk failed on a depth-1 clone (exit 128, "Could not read" the parent commit), so the shallow case could be folded into the walk. It was not: the brief keeps the shallow test as written, and no one else has tested the variable. `git rev-parse --is-shallow-repository` still printed `true` with it set |
| A grafts file named by the environment | With `GIT_GRAFT_FILE` set and no `info/grafts` file, git applied the graft (count 1 for 4 commits). The `info/grafts` test does not see this. With the variable removed from the child's environment the count was 4 again. Closed by the coordinator's decision: the four tests run with every variable that `git rev-parse --local-env-vars` prints removed (§6.2 "The environment of the four tests") |
| A commit-graph file | With a commit-graph file present and an older commit object removed by hand, the walk exited 0; with `-c core.commitGraph=false` it exited 128, also when `core.commitGraph=true` was given through `GIT_CONFIG_COUNT`. On a complete history the option changed neither the exit status nor the time. Closed by the coordinator's decision: the option is part of the walk's command |
| A stale entry still holds data | After the worktree directory was removed by hand, git listed the worktree as `prunable`, and the entry held `HEAD`, `ORIG_HEAD`, `commondir`, `gitdir`, `index`, `logs`, `modules` and `refs` |
| The submodule test works from the entry alone | `git --git-dir=<entry>/modules/lib --work-tree=<same> rev-list --all --not --remotes` printed the commit that was on no remote-tracking branch; the same for `modules/lib/modules/inner`. Without `--work-tree` the call exited 128 (`fatal: cannot chdir to …`) |
| Staged content can be read from the entry alone | `git --git-dir=<entry> diff-index --cached --name-status HEAD` printed `M a` and `A staged.txt`, and nothing for an index that equals HEAD; with `--quiet` the exits were 1 and 0. The same command with `--git-dir` and `--work-tree` on a submodule repository printed its staged file |
| git removes a stale entry without `--force` | `git worktree remove <path>` exited 0 and deleted the entry with `modules/`. After it and `git gc --prune=now` a staged blob was gone |
| The file-system type has a name | The macOS mount table names the type `apfs` |

Not tried: any file system but APFS; a clock that moves backward; a lagging server clock; anything on Linux; a history larger than the synthetic one.

## Choices made in the second fix pass

- The list of file systems holds only `apfs`, because that is the only type anyone has observed. `hfs`, `ext4`, `xfs`, `btrfs` and `tmpfs` are named as candidates, each with what the P05-T01 spike must verify. So no transfer runs on Linux until the spike adds names (coordinator's decision).
- A restore across volumes that meets a type outside the list returns `BROT509`, the code that restore already uses when it cannot proceed with a `held` row.
- The clock tolerance is 0.5 seconds: the margin of 3 seconds less a tick of 2 seconds leaves 1 second.
- brot also reads both clocks each time it reads the current time for the rule for fresh entries, so a clock set forward at that moment and set back later is noticed.
- The direct check of a remote branch reports `BROT504:partial-clone` from step 10c, exit 5, and releases.
- The three tests beside the direct check are kept as the brief says. The argument why the four establish the property is written in §6.2. It takes one thing as given: the walk checks that an object exists, not that its content is undamaged.
- The stale-entry table has one more row than the brief's: the index of each submodule repository, handled as the entry's own index.
- In the stale-entry plan no key selects `--force`.
- Contract C9 gained one stated exception: for a remote branch with no tracking ref, the direct check can first run in step 10c, so `execute` can refuse where `check` passed.
- The type test of the copy stage is applied to the nearest existing directory in T1 and R2, and the directory created in T3 and R3 must be on that same mount.
- The sentence "P05-T01 starts only after both reviewers have confirmed" in the P05-T00 note was replaced, because the owner's automatic endings contradict it.

## Observations made for revision 3

Run once on 2026-11-14 on macOS 27.2 (APFS) with Apple git 2.54.0, in scratch repositories. Nothing was run on Linux.

| Claim | Result |
|---|---|
| Private refs can be listed and backed up in one transaction | `git for-each-ref refs/worktree refs/bisect refs/rewritten` in the worktree lists them; the main checkout does not. One `update-ref --stdin` transaction with `verify HEAD`, a `verify` per private ref and the `create` lines commits as one. A ref cannot be created below `refs/brot/backup/<obj-id>/<k>`, hence `<k>.private/`. With HEAD moved, the transaction creates nothing |
| The same works for a stale entry | With the directory gone, `git -C <common-dir>/worktrees/<entry>` runs `for-each-ref` and the transaction; `git worktree remove <path>` then drops the entry; a worktree re-created from the backup ref has the commit |
| Plain removal refuses or loses what the dispositions table says | An untracked file: exit 128, nothing deleted. An ignored file: deleted, exit 0. A locked worktree: exit 128. A detached HEAD's commit: on no ref afterwards. A commit made on the branch: still on the branch |
| Git drops the administrative entry even when deletion fails | With a file inside a mode-0500 directory: exit 255, the entry gone, part of the directory left |
| Something else at a stale entry's path | `git worktree remove` refuses ("validation failed"), exit 128 |
| Submodules | Removal without `--force`: exit 128. With one `--force`: removed. A submodule's git directory has no `commondir` file; a linked worktree's administrative entry has one |
| The pinned fetch by remote name | With forced extra mappings into a local branch and a tag, and prune, tag-prune and commit-graph settings on: exactly one ref changed; no `FETCH_HEAD`; no commit-graph |
| Rewrites are applied once | With `a.example` → `b.example` and `b.example` → `c.example`, `git ls-remote --get-url` and `git remote get-url --push --all` both printed the `b.example` URL |
| The tracking ref after a push by name | Gone in an ordinary clone; a transaction that deletes a missing ref fails, hence the existence test |
| A fetch by name without `--refmap=` (round 2) | With the extra mapping `+refs/heads/topic:refs/heads/saved`, it overwrote local branch `saved` |
| The full-ref push with a same-named tag (round 2) | With `refs/heads/v1` and `refs/tags/v1` on the remote, it deleted only the branch; repeated after the branch had vanished on the server, it was rejected (`stale info`, exit 1) and the tag survived |
| `option no-deref` (round 2) | With `refs/heads/topicx` a symbolic ref to `refs/heads/valuable`, a plain `delete refs/heads/topicx <sha>` deleted `valuable`; with `option no-deref` it deleted only `topicx` |
| A worktree re-created from its backup ref | `git worktree add --detach <path> refs/brot/backup/<obj-id>/<k>` gives the backed-up commit; a commit made on the branch after the backup transaction is still on the branch after the removal |

The copy-tool and rename observations in design §9.5 "Tried and not tried" come from the coordinator's prototype notes of the same day.

## Choices made in revision 3 that no triage note decided

- The backup-ref layout for private refs: `refs/brot/backup/<obj-id>/<k>.private/<rest>`.
- `<k>` names a backup-ref attempt and `<n>` a quarantine row, so the two are no longer one letter.
- The marker `clean_claims.effect_started_at`, written before `git worktree remove`, `trash::delete` and `git push`; and the rule that a worktree claim is not released while git still lists the worktree.
- A `trash` claim whose effect was started and whose path exists ends as `active` with `needs_validation`, not as the prior status.
- The outcome of `git worktree remove` is read from `git worktree list`; a removal that dropped the entry but left files ends `cleaned`, with exit code `BROT103`.
- Time limits: 120 s for every `git` and `gh` call, 600 s for `git worktree remove`.
- "Credentials removed" keeps an `ssh://` or scp-style user, and the two effective URLs are stored in `locator_json` beside the as-built key.
- The quarantine layout: `record.json` and `item/<basename>` inside the attempt directory; `area.json` in `<machine_id>/`; `<n>.incoming/` and `<n>.restoring/` for unfinished copies.
- The `.purging` rename is gone; `destroy_started_at` records the same fact.
- The transfer runs once, inside the same `object clean` command, after step 10d; its outcome never changes the exit status; no later command retries it.
- Recovery never continues a source deletion; what is left is recorded in `source_left_path` for a person.
- An extended attribute that the operating system adds to the copy by itself does not fail verification.
- `--mode` on a type other than `file` or `directory` is accepted and has no effect.
- `object register` refuses a type that contradicts the disk with `BROT201`.
- A stored `gone` worktree found present again is corrected to `active` with `needs_validation`.

## States that only a person can end

Each is reported by every `doctor` run with its path (design §9.6):
- the remainder of a copy's source that could not be fully deleted (`source_left_path`);
- a directory that `git worktree remove` could not finish deleting;
- a brot-owned quarantine directory that is not empty and that no live row needs (after `--assume-lost`, or after an outside edit); its `record.json` says where the item came from;
- a remainder that purge cannot delete because something blocks it that the deletion rule of design §9.5 does not relax (a system-immutable flag, a Linux immutable attribute, an entry owned by another user): the row stays `held` and every purge retries it; `--assume-lost` can end the row, but the files stay until a person fixes the cause.
