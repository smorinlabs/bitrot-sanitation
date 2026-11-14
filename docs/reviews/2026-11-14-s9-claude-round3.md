# Round-3 review of design §9 "Safe deletion pipeline": BLOCKED, 6 open blockers inside the threat model

**Reviewed:** `/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md` at `be857af` (§9 plus §2, §3 with migration 3, §4, §6.2, §6.3, §8.3, §12, §13, §14, §18), `docs/requirements.md`, `PROJECTS.md` P05, all seven files in `docs/reviews/`, the removed lines of `git diff 43a8531..HEAD`, and the as-built code where the design leans on it. Nothing in any checkout was edited, committed or pushed.

**Evidence labels.** `[V]` = I ran it (macOS, APFS, Apple git 2.54.0). `[C]` = read from as-built code. `[R]` = reasoned from the design text. Scripts and fixtures: `/private/tmp/claude-501/-Users-stevemorin-c-bitrot-sanitation-p02/3a1af2b4-b3ec-4491-b4da-dfe643a29c2a/scratchpad/s9-round3/scripts/` (`wt1.sh`–`wt4.sh`, `lock.sh`, `lock_fsm2.sh`).

**Counting rule.** A finding inside the §9.0 model that can lose data, delete the wrong thing, or leave a claim that no brot command ends is a blocker. Likelihood is reported separately and does not change severity. A refusal that fails safely and leaves the object in a normal status is major or minor.

## 1. Findings inside the threat model

| ID | Severity | Likelihood | Needs a race or crash? | Finding |
|---|---|---|---|---|
| B1 | blocker | low to medium | no | Step 6e exception 1 lets a parent clean take a `quarantined` child whose path was re-created and re-registered with a blocker |
| B2 | blocker | low | no | Step 6e no longer covers a registered worktree whose repository lies under the root (a round-1 protection dropped) |
| B3 | blocker | low | no | The stale-entry plan for a `gone` worktree is not bound to "directory still absent"; `gone` plus present is undefined |
| B4 | blocker | low to medium | crash | A daemon started by a git child keeps the inherited lock; a crashed claim then has no ending command |
| B5 | blocker | very low | crash, then an ordinary prune | Recovery releases a worktree claim without `git worktree repair <original>` |
| B6 | blocker | very low | two brot processes, narrow window | `object restore` under a `cleaning` object's roots is not refused |
| M1–M7 | major | — | — | below |

### B1 — Exception 1 trusts a status, not the path `[R]`
- **Location.** Step 6e: "Exception 1: a `quarantined` child whose item lies outside the plan's roots passes; only its original path is under the root, and that path is absent." §9.4 for a `quarantined` object: `object register` "records the registration; status stays `quarantined`", and `blocker add` is "allowed".
- **Flaw.** "That path is absent" is stated as a fact, not tested. FR-OBJ-7c is bypassed.
- **Scenario.** `obj_5` (`/work/job/out.csv`) is cleaned and held in the central area. The next run re-creates the file and registers it with `--blocked-by-pr`; brot accepts both and the status stays `quarantined`. An agent runs `object clean obj_4 --mode hard` on `/work/job`. Step 6e passes `obj_5`; the new file is deleted with an open blocker on it.
- **Change.** Exception 1 applies only when `locate` on the child's original path returns `Gone` (step 6e, re-read in 10a) and no registration or blocker is newer than the row's `moved_at`; otherwise `BROT503`. The same test should cover a `gone` child that exists again.
- **Test.** P05-TS12 has no re-created-path case; add it.

### B2 — Step 6e dropped worktrees matched by repository `[R]`
- **Location.** Round 1: "including `worktree` and `branch` objects whose repository lies under a root". Now: "(`file`, `directory`, `worktree`, and `branch` objects whose repository lies under a root) that lies inside the set … inside the set when its `(st_dev, st_ino)` is in the step-6a manifest or its canonical path lies under a root."
- **Flaw.** Under the new definition a worktree located elsewhere, whose common git directory is under the root, is not "inside the set". The sentence can be read either way; the identity rule settles it the unsafe way.
- **How the root passes step 6d.** Either `deny.unprotect` names the clone (the documented way to clean an old clone), or the root is a bare repository or a `--separate-git-dir` git directory, which is not "a directory whose `.git` is a directory".
- **Scenario.** `unprotect = ["/Users/s/c/old-clone"]`. A registered `keep` worktree `/Users/s/c/old-clone-fix` holds unpushed commits. `object clean <old-clone> --mode hard` passes; the object store, the worktree's branch and its `refs/brot/backup/*` are deleted.
- **Change.** Restore the round-1 rule: a `worktree` or `branch` object whose repository lies under a root is inside the set.
- **Test.** P05-TS12 has no case; add one.

### B3 — Stale-entry plan deletes a directory that is back `[V]` for git, `[R]` `[C]` for the pipeline
- **Location.** §6.2: "its only plan is `GitBackupRef` from the entry's HEAD, then `git worktree remove <path>` … Its check runs against the administrative entry only". Step 10b re-walks "every root"; this plan has no directory to walk.
- **Flaw.** Nothing requires the directory to be absent at step 10b or at the effect. `derive_status` keeps `gone` `[C]`, and §9.4's reconciliation cell for `gone` is "—", so a stored-`gone` worktree whose directory returned passes stage 1.
- **Verified.** A worktree moved away and back, with an ignored `.env` and an `assume-unchanged` edit: `git worktree remove <path>` exited 0 and deleted the directory. The `ignored-files` (Q-B) and `hidden-changes` checks never ran.
- **Change.** A stored `gone` object that `locate` finds present is corrected and refused (`BROT502`). The stale-entry plan lists the path as a root that must be absent; step 10b and the effect re-`lstat` it (`BROT509`).
- **Test.** P05-TS25: directory moved away, `gone`, moved back with `.env`; the clean refuses and the directory survives.

### B4 — Inherited lock outlives every brot process `[V]` mechanism, `[R]` HTTPS trigger
- **Location.** §6.2: "Every mutating child inherits the object's lock file descriptor". §8.3: "If it is held, a clean, restore or purge is running: report it and change nothing." `--assume-lost`: "The lock rule applies".
- **Verified.**
  - Repository with `core.fsmonitor=true`, steps in pipeline order (read-only checks without the descriptor, capture, verify, then `git worktree repair` and `git worktree remove` with it): a `git fsmonitor--daemon run --detach` process stayed alive and a try-lock reported "held". It was free after `git fsmonitor--daemon stop`. That daemon has no timeout.
  - `git credential-cache--daemon`, started through `git credential approve` with the descriptor inherited, held the lock after parent and child had exited.
- **Scenario.** brot is killed (harness tool timeout) while `git worktree remove` runs. Git finishes; the daemon keeps the lock. The object stays `cleaning`. `doctor --fix` reports a live operation, `object restore` returns `BROT508`, and `--assume-lost` returns `BROT508`, until a reboot or a daemon stop that brot never suggests. §9.6's "Every claim and every row state has a command that ends it" is false here.
- **Also (major).** Without a crash, a retry after a release, or a clean of the re-registered object, gets `BROT508` for the daemon's lifetime.
- **Change.** Run every git child with `-c core.fsmonitor=false`, and the fetch with `-c gc.auto=0 -c maintenance.auto=false`. Do not pass the descriptor to `fetch`, `push` or `gh`: their recovery is already evidence-based. Local git children need a timeout too.
- **Test.** P05-TS15 tests only the direct child. Add: fsmonitor enabled and a cache helper on a scratch socket; the lock is free once the clean exits.

### B5 — Recovery leaves a live worktree prunable `[V]`
- **Location.** §8.3 capture table: "original present, item path absent | the capture never happened …: row `abandoned`; release". No repair.
- **Scenario.** Effect 5 (`git worktree repair <captured>`) ran. Effect 6 refuses (a file appeared). brot renames the directory back and is killed before `git worktree repair <original>`. `doctor --fix` matches that row and releases.
- **Verified.** In that state `git worktree list` shows the captured path as `prunable`; `git worktree prune -v` removes the entry; git in the live directory then exits 128; the index is gone.
- **Change.** Every recovery that ends with the directory at the original path runs `git worktree repair <original>` first and checks its result; on failure it reports and changes nothing.
- **Test.** P05-TS10 kills "before `repair`, after `repair`, and after `git worktree remove`", not between the move-back rename and its repair.

### B6 — Restore under a `cleaning` root `[V]` mechanism, `[R]` pipeline
- **Location.** §9.4 refuses `object register` "inside another `cleaning` object's roots" but `object restore` on `quarantined` "restores the `held` row". §9.5: "Every rename below is relative to an opened parent directory".
- **Scenario.** Process P hard-cleans `/work/job`. Process R restores child `out.csv`, which passed exception 1. R opens `/work/job`; P captures and verifies; R's rename lands in the captured directory; P deletes it. R records `restored`. Other interleavings are caught by step 10b or the post-capture walk.
- **Verified.** A rename through a held directory descriptor landed in the moved directory; the original path did not exist afterwards.
- **Change.** Step 10a try-locks every object that step 6e let through and holds those locks to 10e; add the `BROT508` cell to §9.4.
- **Sub-point (major).** A pin or blocker on an exception-2 same-path object between 10a and 10d succeeds, then step 10d overwrites it with `cleaned`.

### Major
- **M1 — The prune-window residual is mis-stated `[V]`.** §9.6: "the user re-creates the entry with `git worktree repair`". After a prune in the window, `git worktree repair <original>` exited 1 ("unable to locate repository") and git in the directory exited 128. What is lost is the index and per-worktree HEAD; for a worktree that passed the check, HEAD is backed up. What remains is a directory brot can never clean (`BROT103` as a worktree, `BROT505` as a directory). `git worktree lock` before the capture and `unlock` after the repair closed the window in my run.
- **M2 — `BROT504:submodules` can never be cleared `[V]`.** A submodule's `.git` is a file, so step 6d's "a directory whose `.git` is a file" refuses it with `BROT505`. Separately, `git status` in the captured location exits 128 because the submodule's relative gitlink breaks. Contract C9 and P05-TS02 require the override to succeed.
- **M3 — `PROJECTS.md` contradicts the design.**
  - TS13: "the row is `held` and the object `quarantined`" for a re-occupied move back; step 10c says `pending` and `cleaning`. Followed literally, this rebuilds Codex round-2 B9.
  - TS06: "The delete addresses the remote by its name"; §6.2 says "never the remote's name".
  - TS10: "after the capture rename (`held`, `quarantined`)" ignores `verified_at`.
  - T06: `<data>/brot/locks/`. TS05: paths without `<machine_id>`. TS07: the non-overridable list lacks `operation-in-progress`, `symbolic-ref`, `partial-clone`.
- **M4 — `--assume-lost` admits a healthy `held` row `[R]`.** §8.3 requires only that "a plain `doctor --fix` must have left it unchanged", which is true of a normal quarantined item. An agent can orphan a restorable item. §9.4 says "when its item is unavailable". P05-TS26 does not test it.
- **M5 — `held`-row recovery reads path presence only `[R]`.** "Item path absent, original present" is recorded as `restored`, also when the item vanished and the path was re-created; the object turns `active` with no registration (the round-2 M7 pattern). `mount_root` is a name, so another disk at the same mount point reads as "mounted". `expect_dev` and `expect_ino` are recorded and never used.
- **M6 — The central quarantine area follows `XDG_DATA_HOME`, not the database `[R]`.** Locks moved beside the database (round-2 M4); the area did not. Two shells with one `BROT_DB` and different `XDG_DATA_HOME` see each other's rows as "outside the quarantine areas", which is a sanctioned `--assume-lost` case.
- **M7 — File bind mounts `[R]`, Linux, not run.** Step 6c tests "every directory in the walk". A bind-mounted file passes, moves with the capture, and `unlink` then fails; a `hard` clean ends as a partial `held` remainder that restore refuses.

### Minor
| # | Issue | Change |
|---|---|---|
| m1 | A worktree made with `--relative-paths` fails `git status` in the captured location (exit 128) `[V]`; it works after `repair <captured>` | State the limit or repair before verifying |
| m2 | The fetch writes a for-merge `FETCH_HEAD` entry `[V]` | Add `--no-write-fetch-head`; drop `FETCH_HEAD` from C4 |
| m3 | URL normalization drops user and port; step 2a's exact fetch-URL comparison `[C]` is what covers `git remote set-url`, and the design never says so | Say so; keep the port |
| m4 | Recovery wording: "nothing was deleted yet" is false after an interrupted `git worktree remove`; "capture never happened" is false when `verified_at` is set | Reword |
| m5 | A move back that fails for another reason (the original's parent removed) has no row | Add one |
| m6 | With the claim row missing, `hard` and `quarantine` cannot be told apart | Store the mode on the row |
| m7 | Exception 2 admits a `quarantined` same-path object, which ends `cleaned` with a live `held` row | Exclude it |
| m8 | Limits missing from §9.6: a branch checked out after step 10b; commits held only by the worktree's HEAD reflog or `refs/worktree/*`; another registry's `keep` | List them |
| m9 | `/tmp/.brot-quarantine/` belongs to the first user; every other user gets `BROT509` | Name it per user |
| m10 | §4 still says `<data>/brot/migrate.lock`; §14 `BROT301` omits `quarantine purge <id>`; the P05 deliverable shows removal at the original path | Align |
| m11 | Step 2a re-runs `canonicalize`, which as built fails on a missing path `[C]`, so the `gone`-worktree route cannot pass it | Define it |

## 2. Outside the threat model
- **Stale-entry effect after the B3 fix.** A directory created between the last absence check and `git worktree remove`. No flag exists; list it.
- **Credentials on argv.** The validated URL is visible in `ps` to other local users. No single flag.
- **Lock file unlinked and re-created** by another process gives two holders. No flag.
- **A copied database** shares `machine_id`. The exclusive attempt directory refuses collisions; a purge from the copy still deletes the original's item. No flag.

## 3. Judgment on the threat model
The line is defensible: brot cannot exclude other programs, so detection plus undoable effects is the honest promise, and §9.6 excuses no ordinary case as a deliberate race. Two corrections. First, between brot's own processes exclusion is achievable and should be the promise: B6 and the same-path gap are missing reservations, not residuals. Second, a listed residual should be closed when a small change closes it: by my counting rule the prune window is not a blocker only because nothing that passed the check is lost, yet `git worktree lock` removes it and its stated recovery is wrong. **Dead ends:** the claim that only three states need a person does not hold. Add: a lock held by a daemon or a hung local git child (B4); a worktree directory whose entry was pruned (M1); a capture whose original stays occupied, which needs someone to free the path or becomes the "item left after `--assume-lost`" state.

## 4. Round-2 findings not fully resolved
| Round-2 ID | What remains | Test gap |
|---|---|---|
| Codex B3 | B5, M1, M2 | TS10 lacks the kill between move back and repair; TS25 has no prune case |
| Codex B9 | Design resolved | TS13 still demands `held` + `quarantined` |
| Codex B6 | Design resolved | TS06 says "by its name" |
| Codex B10 | B4 | TS15 covers the direct child only |
| Codex B8, Claude B4 | M7 | TS03 and TS05 use directory binds |
| Codex B2 | M6 | TS05 first clause lacks `<machine_id>` |
| Claude B1 | M4, M5 | TS26 has no healthy-row case; TS10 has no disk swap |
| Claude M4 | T06 path | — |
| Claude M5 | B1, B6 sub-point | TS12 has no re-created path |
| Claude M7 | M5 | TS10 asserts `restored` |
| Claude M9 | M2 | — |
| Claude m14 | B3, m11 | TS25 covers the plain case only |
| Round-1 Codex #5, Claude B1 | B2 | TS12 |

**Consistency.** Every stage and step reference resolves. Every code used in §9 is in §14 with the same exit code; none was renumbered or reused; `BROT509` is the only addition. Status, table and column names match §2 and §3. Stale spots are M3 and m10.

**Claims that held `[V]`.** A cross-directory rename changes only the moved root's ctime. `git worktree remove` drops a stale entry when the directory is missing. `--no-write-fetch-head` works. A lock held across a child that exits is free afterwards.

**Owner decisions as written.** Q-A: on a non-central volume a parent with registered children can be cleaned only after purging them, so retention does not survive there. Q-B: holds through the capture; B3 bypasses it. Q-C: M2. Q-D: section 3.

## 5. Not assessed
- Anything on Linux: bind mounts, `renameat2`, tmpfs, `STATX_MNT_ID`.
- The `trash` crate 5.3.0: which delete method, and Finder dialogs in an agent shell.
- A real HTTPS fetch with the cache helper (I used `git credential approve` as a stand-in).
- Exclusive rename and `flock` on exFAT, SMB and NFS.
- Power-loss durability; real GitHub behavior; P03 `db prune` and `db import`.
- No §9 implementation exists, so every pipeline statement is from the text.

Open blockers (inside the threat model): 6