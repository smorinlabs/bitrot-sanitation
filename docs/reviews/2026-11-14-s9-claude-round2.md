# Round-2 review of design §9 "Safe deletion pipeline" — gate result: BLOCKED (4 open blockers)

Reviewed `/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md` at `43a8531` (§9 plus §2, §3 with migration 3, §4, §6.2, §6.3, §8.3, §10.4, §12, §13, §14), `docs/requirements.md`, `PROJECTS.md` P05, the four files in `docs/reviews/`, and the as-built code where the design leans on it. Read-only: nothing was edited, committed or pushed.

Scratch fixtures are in `/private/tmp/claude-501/-Users-stevemorin-c-bitrot-sanitation-p02/3a1af2b4-b3ec-4491-b4da-dfe643a29c2a/scratchpad/s9-round2` (subdirectories `g1`, `g2`, `g3` for git; `fs1`, `excl` for the filesystem; `sq`, `sq2` for SQLite; `scripts`). Host: macOS, APFS, Apple git 2.54.0, SQLite 3.54.

**Evidence labels.** `[V]` = I ran it in scratch. `[C]` = read from as-built code. `[R]` = reasoned from the design text only.

**Summary.** The revision resolves most round-1 findings; the claims I could test mostly hold (list at the end). Four flaws remain that can lose data, delete the wrong thing, or leave a state no `brot` command ends. Two are in mechanisms the revision added (the "evidence unavailable" rule; the `st_dev` mount test), two are in git behaviour the revision kept. Each closes with a few sentences of design text.

| ID | Severity | Likelihood | Finding |
|---|---|---|---|
| B1 | blocker | high on Linux, medium on macOS | "Evidence unavailable" never ends when the directory is gone for good: `cleaning` or `quarantined` forever |
| B2 | blocker | low-medium | A worktree with a paused rebase passes every check; removal discards the autostashed uncommitted work |
| B3 | blocker | low | `git push --delete … <remote> <name>` deletes a same-named remote tag when the branch vanished after the fetch |
| B4 | blocker | low, Linux only | A same-filesystem bind mount is invisible to the `st_dev` test; purge and `hard` unlink through it |
| M1–M12 | major | — | 12 wrong-behaviour or stuck-with-manual-escape findings, below |

---

## Blockers

### B1 — "Evidence unavailable" is permanent when the missing directory never returns `[R]`
- **Location.** §8.3 "Absent means absent": "When a containing directory is missing (an unmounted volume, a moved tree), the evidence is unavailable: `doctor --fix` reports the object and changes nothing, and recovers it on a later run once the volume is back." §8.3 `held` table: "a containing directory missing | evidence unavailable: reported, never changed". §9.5 restore: "refuses with `BROT509` and changes nothing"; purge: "skipped and reported (`BROT509`), the row unchanged". §9.6: "A claim always ends".
- **Flaw.** The rule cannot tell an unmounted volume from a deleted directory. No other command ends the state: §9.4 gives `BROT508` for every writer on `cleaning`, `BROT503` for `clean` and `mark-cleaned` on `quarantined`, and `db prune` skips both. The stuck object also blocks every ancestor directory through step 6e (`BROT503` or `BROT508`, no override).
- **Scenario 1 (`held` row).** `/Volumes/ext/proj/sub/data.bin` is cleaned in default mode; the item goes to `/Volumes/ext/proj/sub/.brot-quarantine/7/3/data.bin`. The user runs `rm -rf /Volumes/ext/proj/sub`. From then on: restore `BROT509`; purge skips it and exits 1 on every run; `doctor --fix` reports and changes nothing; `mark-cleaned` `BROT503`. `obj_7` is `quarantined` forever, and a directory object `/Volumes/ext/proj` can never be cleaned.
- **Scenario 2 (claim).** A clean of `/tmp/job/out` is killed between steps 10a and 10d (a harness tool timeout sends SIGKILL). `/tmp/job` is then removed. The original's parent is missing, so the object stays `cleaning` and every command returns `BROT508`. On Linux with `/tmp` on tmpfs, every reboot produces scenario 1 for all volume-side items under `/tmp` (reasoned; not run).
- **Scenario 3 (literal reading).** For a volume-side item, a kill during step 10b happens before `.brot-quarantine/` exists. "The item's `<obj-id>/` directory or the quarantine area above it" is then missing, so the rule reads "unavailable" although the original is still in place.
- **Only exit today.** Re-create the deleted directories by hand so the rule reads them as absent. The design never offers this.
- **Change.** (a) For a volume-side item, define the containing directory as the original's parent, and state that "original present" alone proves the capture never happened. (b) Record the volume's mount root in the `quarantine_items` row (migration 3 is not written yet); evidence is "unavailable" only while that mount root is not mounted; otherwise a missing directory counts as absent and the both-absent rules apply. (c) Add an explicit exit for what remains, for example `doctor --fix --assume-lost <id>` from an `agent` or `human` caller.
- **Test.** Extend P05-TS10 and TS05: parent directory deleted on a mounted volume, for a `pending` claim and for a `held` row; `doctor --fix` ends both, and `quarantine purge` exits 0 afterwards. Add the kill-before-`mkdir` case on a second volume.

### B2 — Worktree with an operation in progress: the autostash is destroyed `[V]`
- **Location.** §6.2 worktree `check` (the seven checks) and effect "`git -c status.showUntrackedFiles=all worktree remove <path>`, so git itself refuses a file created after the check". §9.6: "Every git branch and worktree HEAD that brot removes stays reachable". FR-DEL-4: "no uncommitted or untracked changes".
- **Flaw.** The checks read HEAD, the index and the working tree. Per-worktree state under `<common-dir>/worktrees/<name>/` is never checked: `rebase-merge/autostash` (a commit ID in a file, held by no ref), `MERGE_AUTOSTASH`, `refs/bisect/*`, `refs/worktree/*`, `refs/rewritten/*`.
- **Verified (`g1`).** A worktree with a pushed branch and one uncommitted edit; `git rebase -i --autostash main` stopped at `break`. Then: `git status --porcelain=v2 --untracked-files=all --ignore-submodules=none` printed nothing; `git ls-files -v` showed only `H`; `git rev-list HEAD --not --remotes` printed nothing; the worktree was not locked. `git -c status.showUntrackedFiles=all worktree remove ../wt1` exited 0. Afterwards `git fsck --unreachable --no-reflogs` listed `unreachable commit c4b3e2f…`, the autostash holding the edit to `a.txt`. The backup ref pins HEAD only.
- **Change.** Add a refusal key `BROT504:operation-in-progress` when the worktree's git directory holds `rebase-merge/`, `rebase-apply/`, `MERGE_HEAD`, `CHERRY_PICK_HEAD`, `REVERT_HEAD`, `BISECT_LOG`, `sequencer/` or `MERGE_AUTOSTASH`. Make it non-overridable, or overridable only when the autostash commit and every per-worktree ref are pinned under backup refs in the same `update-ref` transaction.
- **Test.** P05-TS11: the fixture above refuses; if an override is allowed, the autostash commit resolves from a backup ref after `git gc --prune=now`.

### B3 — The leased push addresses the branch by short name and can delete a tag `[V]`
- **Likelihood: low.** It needs a tag and a branch with the same name on the remote, and the branch must disappear on the server between `GitFetchPinned` and the push (GitHub auto-delete after a merge, or a second clone cleaning the same branch; the per-object lock is per database and per clone).
- **Location.** §6.2 remote-branch effect 3: "`git push --delete --force-with-lease=refs/heads/<name>:<sha> <remote> <name>`", described as "FR-DEL-7 command verbatim".
- **Verified (`g2`).** With `refs/heads/v1` and `refs/tags/v1` both on the remote, the command printed `error: dst refspec v1 matches more than one` and changed nothing: that branch can never be cleaned (`BROT103` on every attempt). After I deleted `refs/heads/v1` on the server (simulating the race), the same command printed ` - [deleted]         v1`; `git ls-remote` went from `refs/heads/main refs/heads/other2 refs/heads/v1 refs/tags/v1` to `refs/heads/main refs/heads/other2`. The tag was deleted. The lease names only `refs/heads/v1`, so it did not apply. `brot` would record `cleaned`; the backup ref holds the branch commit, not the tag.
- **Change.** Push the full ref: `git push --force-with-lease=refs/heads/<name>:<sha> <remote> :refs/heads/<name>`. Verified: with both refs present it deletes only the branch; with the branch already gone it is rejected (`! [rejected] (delete) -> v2 (stale info)`) and the tag survives. This departs from FR-DEL-7's literal command, so it needs a row in §9.7.
- **Test.** P05-TS06: a remote with a same-named tag; and the branch removed on the server between fetch and push. The tag survives both.

### B4 — A same-filesystem bind mount passes the mount test `[R, Linux only, not run]`
- **Location.** Step 6c: "A root whose `st_dev` differs from its parent's, or any entry whose `st_dev` differs from the root's, refuses". §9.5 purge and `hard`: "never crossing an `st_dev` boundary". Step 6d: "matched, as walked and as its `realpath`".
- **Flaw.** A bind mount of a directory on the same filesystem reports the same `st_dev` and is not a symlink. Step 6c does not see it and `realpath` does not resolve it. Round-1 Codex #1 named this case: "A bind-mounted alias of a protected directory can evade pathname-based protection."
- **Scenario.** On Linux, `/home/u/work/job/keys` is a bind mount of `/home/u/.ssh` (chroot or sandbox setups). `brot object clean` on directory `/home/u/work/job` passes stage 6. The capture rename succeeds (the kernel refuses to rename a mount point, not its parent). `--mode hard`, or `quarantine purge` 14 days later, descends into `keys` and unlinks the files of `~/.ssh`. FR-DEL-3 ("always blocks deletion") is bypassed.
- **Change.** On Linux, detect mounts by mount ID: `statx` with `STATX_MNT_ID` per entry, or open every directory with `openat2(RESOLVE_NO_XDEV)`, in the step-6a walk, in purge and in `hard` deletion. Refuse with `BROT505`. macOS has no bind mounts.
- **Test.** Linux, inside `unshare -Urm`: a same-filesystem bind under the root refuses with `BROT505`; a purge of an item with a bind mounted into it unlinks nothing under the bind source. No Linux runtime was running here, so I did not confirm it.

---

## Major

**M1 — Capture verification can never pass: rename changes the root's ctime `[V]`.** Step 6a records "size, mtime, ctime and inode" per entry; §9.5 says after the capture "its identity … and manifest must equal step 6a's". In `fs1`, `mv` within one APFS volume changed the ctime of the renamed file and of the renamed directory (descendants unchanged). Linux does the same. For a `file` object the root is the only entry, so every capture mismatches, moves back and refuses with `BROT509`. Change: exclude the root entry's ctime from the post-capture comparison (keep it at step 10b).

**M2 — Deny entries are not resolved by the function the design names `[C]`.** Step 6d and §13: "Each entry is canonicalized with the `file` locator function … so `/etc` also matches `/private/etc` on macOS" and "a symlinked `$HOME` matches through its target". `canonical_path` in `crates/core/src/types/path.rs` resolves the parent and deliberately does not follow the final component, so `/etc` stays `/etc`. With `~/.ssh` as a symlink (dotfile managers), a key registered by either path has the locator `/Users/s/dotfiles/ssh/id_ed25519`, which matches neither form. P05-TS03 asserts the right behaviour, so the text contradicts its own test. Change: resolve each entry fully with `realpath` (final component followed) and keep the written form too.

**M3 — A failure or crash between the capture rename and the end of verification `[R]`.** Step 10c puts the point of no return at "the capture rename succeeds and the identity and manifest match", and before it "release; the `pending` row becomes `abandoned`"; release says "(nothing was moved)". An I/O error during the post-capture re-walk therefore releases with the item already in quarantine: row `abandoned`, object back to `active` then `gone`, and `restore` answers `BROT301`. Separately, §8.3 "original absent, item path present → row `held`" promotes a capture that was never verified, and purge deletes it after retention, against §9.6's first guarantee. Change: any failure after the rename takes the move-back path; recovery moves an unverified capture back with an exclusive rename and releases, or migration 3 stores a "verified" marker.

**M4 — The lock directory is not tied to the database `[C]`.** Step 10a and §13 put locks at `$XDG_DATA_HOME/brot/locks/`, while `BROT_DB` moves the database. As built, `migrate.lock` lives beside the database (`side_paths` in `src/sqlite.rs`). Two processes with the same `BROT_DB` and different `XDG_DATA_HOME` take different lock files, so `doctor --fix` releases a live claim (round-1 B6), and step 10d then fails with `BROT508` over a captured item. Change: locks live beside the database file, like `migrate.lock`.

**M5 — Cleaning children first dead-ends the parent `[R]`, `[C]` for the type check.**
- Step 6e and P05-TS12 refuse a parent while a child is `quarantined`. In the default mode "clean the children first" therefore blocks the parent for the 14-day retention, and `quarantine purge` has no per-object form (§12.1a: only `--older-than`), so the only exit is purging every held item.
- Leftover directories: rmdir of emptied `<obj-id>/` and `.brot-quarantine/` is stated for restore and purge only. It is not stated for a `hard` success, a release after the directories were made, or a move-back. Step 6d then refuses every ancestor directory with `BROT505`, which no override clears.
- Same-path objects deadlock: `PathType::canonicalize` does not check the file type, so a `file` and a `directory` object (or a `directory` and a `worktree` object) can share a path. Under 6e each refuses the other with `BROT503`; `mark-cleaned` refuses while the path exists.
- P05-TS12 contradicts 6e: it expects "a `file` and a `directory` sharing a path" to reach the claim and get `BROT508`.
- Change: let a `quarantined` child whose item lies outside the plan's roots pass 6e; add `quarantine purge <id>…`; rmdir on every exit path; exempt same-path objects of another type and end them with the clean.

**M6 — Step 6e matches stored locator strings `[C]`.** A path registered before it exists keeps its typed spelling (`stored_name`, `resolve_existing`). A `keep` child registered as `/private/tmp/Job/out.csv` before `/private/tmp/job` was created does not "lie under" the root `/private/tmp/job` on a case-insensitive volume, so the parent's clean takes it (FR-OBJ-7c; round-1 B1). Change: in 6e re-run `canonicalize` on each live path object, or match by `(st_dev, st_ino)` against the step-6a manifest.

**M7 — Purge revives an object without a registration `[R]`.** §9.5: after purge, a present original path means "`active`, re-derived". §2 says "`cleaned` is final until a new registration revives it". The re-created content was registered by nobody, inherits the old object's trust, and gets no `needs_validation` (§3.4 sets it only on a hook or unattributed revival of `cleaned`/`gone`). A later clean of that ID removes it. Change: purge sets `cleaned` unless a registration arrived after `moved_at`; then apply §3.4's revival rule.

**M8 — `checked-out` misses a branch under rebase in another worktree `[V]`.** §6.2 reads `git worktree list --porcelain`, which showed `detached` for a worktree mid-rebase (`g1`). `git branch -d wtb` refused ("used by worktree at …"), while the `update-ref` transaction deleted the branch; the rebase then ended with `error: could not update refs/heads/wtb`, leaving the rebased commits on a detached HEAD. Change: also refuse when any worktree's `rebase-merge/head-name`, `rebase-apply/head-name` or `BISECT_START` names the branch.

**M9 — A nested linked worktree inside a worktree plan is not protected `[V]`.** Step 6d denies linked-worktree roots only "in a `file` or `directory` plan". In `g2`, an unregistered worktree under an ignored `.claude/worktrees/` inside a linked worktree: the outer `git status` was empty, `--ignored=matching` listed only `! .claude/`, and `git worktree remove` (no `--force`) exited 0 and deleted the inner worktree with its uncommitted file. In `brot` this needs the `BROT504:ignored-files` override, whose caller sees one directory name. Change: apply the linked-worktree deny rule to every `.git` file below the root of any plan.

**M10 — Two non-overridable keys refuse ordinary setups permanently `[V]`.**
- `hidden-changes`: a sparse checkout sets `skip-worktree` on every excluded path (`git ls-files -v` printed `S d2/g` with an empty status). Every sparse worktree is refused with "clear the bits first". Change: refuse only when a `skip-worktree` path exists on disk.
- `remote-url`: with `url."git@github.com:".pushInsteadOf "https://github.com/"`, `git remote get-url origin` printed `https://github.com/o/x.git` and `get-url --push --all` printed `git@github.com:o/x.git`. The rule "push or fetch URL differs from the recorded URL" then refuses forever. Change: compare the push URL with a push URL recorded at registration, or normalise both to host and path.

**M11 — Two §6.2 git claims are false in common repositories `[V]`.**
- "`GitFetchPinned` fetches the one ref and nothing else": in `g3` the pinned command printed `Fetching submodule sm` and moved the submodule's `origin/main`. Add `--no-recurse-submodules`.
- "On success git also deletes the local tracking ref": in a `--single-branch` clone the tracking ref created by the pinned fetch was still present after a successful `push --delete`. C7's remote-branch postcondition fails there and `locate` reports a `cleaned` branch as existing. Change: delete the tracking ref explicitly at the leased commit after the push.

**M12 — `doctor --fix` still turns objects on an unmounted volume `gone` `[C][R]`.** Step 2b fixes this for `object clean` only. §8.3 step 1 runs `locate`, which is a bare `lstat` (`path.rs`), so `doctor --fix --all` with a volume unmounted marks every object on it `gone`, and `db prune` may then delete the records (G-1). Change: apply step 2b's missing-parent rule in §8.3 step 1 and in P03-T04.

---

## Minor

| # | Location | Issue | Change |
|---|---|---|---|
| m1 | §8.3 "From the claim row" vs "No claim row" | One says a `cleaning` object with no claim row "is reported and never changed"; the other ends it as `active` with `needs_validation`. P05-TS10 follows the second | Delete the first sentence |
| m2 | P05-TS06 vs step 10b | The test expects `BROT504:remote-url` for a `git remote set-url` "between planning and step 10b"; step 10b refuses with `BROT509` | Align the test |
| m3 | §6.3 C4/C5, P05-TS08 | `plan.destinations` contains `<n>`, assigned in step 10a, yet the dry-run output must "equal the executed plan" | Print `<n>` as a placeholder; say so |
| m4 | §9.3, P05-TS08 `[V]` | Stock SQLite 3.54.1 creates `-shm` (32768 bytes) and an empty `-wal` on a read-only open of a closed WAL database and leaves them. "Writes nothing anywhere" and "the WAL file … unchanged" fail literally | State the exception; compare WAL content |
| m5 | Step 10d, §8.3, §14 | Claim row present with the `pending` row missing has no recovery rule; §14 `BROT508` omits the step-10d case | Add both |
| m6 | §9.5 purge vs step 10c | Purge has no branch for an existing `<n>.purging` (a missing item is "skipped"), yet step 10c says "`quarantine purge` retries the remainder"; the retention window also delays that retry | Add the branch; exempt remainders from the window |
| m7 | §9.6 | "`doctor --discover` finds the path again (FR-STAT-3)": FR-STAT-3 covers worktrees and local branches, not files | Reword |
| m8 | Step 6d example | `unprotect = ["/Users/s/c/old-clone"]` leaves "every path inside a primary repository's git directory" denied, so the documented edit cannot work (FR-DEL-3) | Unprotecting a root covers its git directory |
| m9 | §6.2 local branch | "merged into its base": the base is defined nowhere (FR-DEL-4); TS17 implies HEAD | Define it |
| m10 | §14 | No code was renumbered and `BROT509` is appended. `BROT501` now also means schema *behind* (as-built variant `SchemaTooNew`, hint "upgrade brot"); `BROT502` also means "unknown, nothing corrected" | Note the widened meanings and fix the hint |
| m11 | §9.5 `EXDEV` | Equal `st_dev` with `EXDEV` "releases with `BROT101`": the item can never be quarantined or hard-deleted | Fall back to the beside-item location |
| m12 | §9.6 limits | Not listed: under a cleared `dirty-tree` (`--force`) git refuses nothing after step 10b; a non-disposable ignored file created after 10b is deleted | Add both |
| m13 | Step 10a item 1 | "the statuses of the registered objects under the roots" does not say that an object registered since 6e must refuse | Compare the set, add a TS12 case |
| m14 | §6.2, §8.3 worktree | A worktree whose directory was deleted by hand (administrative entry remains) is not `Gone`, and `check` cannot run in it: no path through the pipeline | Define the plan for a prunable worktree |
| m15 | §17 | The NFR-2 row cites §1.2 and §5, not §9 "Network" or P05-TS21 | Add them |

---

## Round-1 findings not fully resolved

| Finding | Status | Why | Covering test |
|---|---|---|---|
| Codex #1 (binding, mounts) | partly | Same-filesystem bind mounts (B4); root ctime makes verification unpassable (M1) | TS03 has no same-device bind; TS05/TS13 would expose M1 |
| Codex #5, Claude B1 (contained objects) | resolved, new problems | Parent dead-ends and same-path deadlock (M5); stale spellings escape 6e (M6); nested worktree in a worktree plan (M9) | TS12 contradicts 6e; no test for M6, M9 |
| Codex #6, Claude B6 (live claim) | partly | Lock directory not tied to `BROT_DB` (M4) | TS15 uses one data dir |
| Codex #7 (unavailable volumes) | resolved, new problem | The rule creates permanent states (B1) | TS10 only tests a volume that returns |
| Codex #8 (local branch) | partly | Transaction verified sound; `checked-out` misses a rebase (M8) | none |
| Codex #9, Claude B8 (remote pinning) | partly | Short-name push (B3); `pushInsteadOf` (M10); submodule recursion (M11) | TS06 has none of the three |
| Codex #11 (worktree recoverability) | partly | HEAD is pinned; autostash and per-worktree refs are not (B2) | none |
| Claude B2 flaw 4, Codex #17 (C7) | partly | Tracking ref survives in single-branch clones (M11) | TS01/TS02 use full clones |
| Claude B4 (unseen files) | partly | Sparse checkout false positive (M10); nested worktree (M9) | none |
| Claude B5 (`abandoned` leftovers) | partly | Emptied directories not removed on every path (M5); stranded item (M3) | none |
| Claude B9 (deny list) | partly | Wrong canonicalization function (M2); unprotect example (m8) | TS03 would catch M2 |
| Claude M1 (commands by status) | resolved, new problem | Purge revival without registration (M7) | TS05 asserts the revival |
| Claude M2 (stage 2) | partly | `doctor` still marks unmounted objects `gone` (M12) | none (P03) |
| Codex #14, Claude M3 (dry run) | partly | `-shm`/`-wal` creation (m4) | TS08 as worded may fail |
| Codex #19b (10b code) | partly | TS06 disagrees with step 10b (m2) | — |

Everything else in the resolution map reads as resolved where it says, with a test that would catch a violation.

## Owner decisions, reviewed as written (option A)
- **Q-A (quarantine never copies):** safe against data loss; not safe against stuck states as written (B1, M5, m11). Viable with those changes.
- **Q-B (ignored files):** safe as written once the nested-worktree rule (M9) is added; `--ignored=matching` shows a whole ignored directory as one entry.
- **Q-C (override clears named keys only):** safe as written. M10 is an availability problem of two non-overridable keys, not a safety one.

## Consistency check
- Every stage and step reference resolves (1–10, 2a–2g, 6a–6e, 10a–10e).
- Every code used in §9 is in §14 with the same exit code; none renumbered; `BROT509` is new (as-built enum ends at `BROT508`).
- Status names match §2. Table and column names match §3. Migration 1 already allows the `pending`/`abandoned` states and the `purge`, `override`, `doctor-fix` actions `[C]`.
- `PROJECTS.md` mismatches: TS06 (m2), TS12 (M5), TS08 (m3, m4).

## Claims that held when tested `[V]`
- `git update-ref --stdin`: `create` on an existing ref aborts the whole transaction including the `delete`; a moved branch aborts it and creates no backup ref.
- `verify HEAD <sha>` run in a linked worktree checks that worktree's HEAD.
- The pinned fetch pruned nothing under `fetch.prune`, `fetch.pruneTags` and the per-remote equivalents (V11).
- A missing ref prints `fatal: couldn't find remote ref refs/heads/<name>` under `LC_ALL=C`, exit 128.
- `push --delete` removes the tracking ref in a normal clone.
- macOS `renamex_np(RENAME_EXCL)` returns `EEXIST` for an existing file, a dangling symlink and an empty directory.
- `rustix` 1.1.6 exposes `renameat_with` on Apple and Linux targets (source read, V10).

## Could not assess
- Anything on Linux: B4, tmpfs, `renameat2` on real filesystems. No Linux runtime was running.
- The `trash` crate 5.3.0: delete method, an automation permission prompt in an agent shell, behaviour on volumes without a Trash. The crate source is not on this machine.
- Exclusive rename on exFAT, SMB and NFS; `flock` on network filesystems.
- P03 behaviour not yet designed in detail: `db import` of foreign `held` rows, `db prune`.
- Real GitHub behaviour (auto-delete timing, protected branches, `gh pr close`).

Open blockers: 4