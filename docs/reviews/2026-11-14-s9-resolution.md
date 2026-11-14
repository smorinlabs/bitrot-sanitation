# Resolution map for the design §9 reviews (P05-T00, round 1)

This file maps every finding of the two round-1 reviews to the place in `docs/design.md` where the revised text resolves it, and to the `PROJECTS.md` P05 test that would catch a violation. Finding numbers are the reviews' own. Resolutions follow `2026-11-14-s9-triage.md`. Three owner decisions remain open and are written with working default option A: Q-A (cross-volume quarantine), Q-B (ignored files in a worktree), Q-C (what an override clears). Every place that depends on one is marked "Pending owner decision Q-A/Q-B/Q-C" in the design.

Stage and step labels follow the revised design: stages 1–10, steps such as `6d` and `10c`. In round 1 the sanity steps were numbered 1–3 and dry run was stage 9; the reviews' references to "stage 10b" and "6b/6c" use that older numbering.

Rows marked **(no triage decision)** were resolved in the safest direction without a coordinator decision; the reviewers should check them in round 2.

## Codex review (`2026-11-14-s9-codex.md`)

| # | Severity | Finding | Resolved at | Test |
|---|---|---|---|---|
| 1 | blocker | Re-`lstat` does not bind the delete to the checked object; mount points; new entries | §9 step 6a (identity and manifest), step 6c (mount points, `BROT505`), step 10b (re-walk), step 10c and §9.5 (capture into a brot-owned location, verify identity and manifest, move back on mismatch, `BROT509`); `hard` deletes from `<n>.purging` only; §9.5 exclusive rename via `rustix` | P05-TS03, TS13 |
| 2 | blocker | Restore can overwrite a newly occupied destination | §9.5 restore: one exclusive rename; `EEXIST` (dangling symlink included) is `BROT507`; no fallback (`BROT509`) | P05-TS05 |
| 3 | blocker | Cross-volume verification expires before source deletion | §9.5 `quarantine` (Q-A option A): quarantine never copies, so there is no verify-then-delete window; §9.7 departure from FR-DEL-14 | P05-TS05 |
| 4 | blocker | Cross-volume recovery lacks durable evidence; metadata fidelity | §9.5 (Q-A option A, no copy: the item keeps its inode, so symlinks, empty directories, xattrs and resource forks move with it); §8.3 recovery uses only atomic-rename evidence and treats an unavailable volume as no evidence; §3.2 migration 3 note: option B would add a manifest digest column | P05-TS05, TS10 |
| 5 | blocker | Cleaning a parent bypasses a registered child's protections; overlapping claims | §9 step 6e (`BROT503` for any contained object not `cleaned`/`gone`, `BROT508` for a `cleaning` one); step 10a item 2 (overlap with another `cleaning` object refuses atomically) | P05-TS12 |
| 6 | blocker | `doctor --fix` can release a live cleaner's claim | §9 step 10a (per-object lock `locks/obj_<id>.lock`, held through 10e); §8.3 "Lock first"; step 10d requires the claim and `pending` rows | P05-TS15, TS14 |
| 7 | blocker | Restore and purge are not mutually exclusive; no crash recovery for them; tampering; unavailable volumes | §9.5 restore and purge take the per-object lock; purge renames to `<n>.purging` first; §8.3 `held`-row table and "Absent means absent"; tampering with a held item is a §9.6 limit | P05-TS05, TS10, TS15 |
| 8 | blocker | Local branch delete not leased to the backed-up commit | §6.2 local branch `GitBranchDeleteLocal`: one `git update-ref --stdin` transaction (`create` backup, `delete refs/heads/<name> <sha>`); `checked-out` refusal; no `git branch -d` | P05-TS17 |
| 9 | blocker | Git effects not pinned to the recorded remote; fetch pruning | §6.2 remote branch: one push URL equal to the recorded URL, fetch URL too (`BROT504:remote-url`, not overridable), re-checked in step 10b; `GitFetchPinned` with explicit refspec, `--no-tags` and `-c …prune=false`; `GitCli` clears repository-selection variables | P05-TS06, TS23 |
| 10 | blocker | Ignored worktree files destroyed without an override | §6.2 worktree check `ignored-files` (Q-B option A, `delete.worktree-disposable`); §9.2 key table; §13 project config may not set the list | P05-TS11 |
| 11 | blocker | Stale remote-tracking refs do not prove recoverability | §6.2 backup refs: worktree HEAD always pinned before `git worktree remove`; §9.6 states the check's limit honestly | P05-TS11 |
| 12 | blocker | Repeated cleanup overwrites the backup ref | §6.2 backup refs `refs/brot/backup/<obj-id>/<n>`, create-only, recorded in `clean_claims.backup_ref` and the `clean` action, never deleted in v1; §9.7 departure from FR-DEL-7 | P05-TS06 |
| 13 | blocker | "Any status → gone" erases `keep` | §2 "Existence never overrides intent" and diagram; §8.3 step 1; §9.4 reconciliation row; PROJECTS.md P03-T04 | P05-TS18 |
| 14 | major | `--dry-run` still writes (git index, migrations, fetch); WAL | §9.3 (read-only database open, `BROT501` on a schema-behind database, no fetch before stage 8, `GIT_OPTIONAL_LOCKS=0`); §4 sequence exemption | P05-TS08 |
| 15 | major | Fresh status omits type checks | §9 step 2e (one-directional correction `ready` → `active`, `BROT502`; stage 4 then refuses) | P05-TS04 |
| 16 | major | Type checks and git primitives accept different conditions; no branch override variant | §6.2 (`update-ref` matches brot's predicate; `locked` not overridable, one `--force` only; `submodules` refusal); §9.2 effect-variant column; §6.3 C9 | P05-TS01, TS02, TS11 |
| 17 | major | C7 cannot hold for a PR | §6.3 C7 per-type postconditions | P05-TS01 |
| 18 | major | Human `--force` has no reason source | §9.2 (`--reason` for both; TTY prompt; `BROT205`) | P05-TS07 |
| 19a | minor | Stage 7 `BROT201` vs §14 `BROT402` for `--force` without a TTY | §9 stage 7 row and §9.2: `BROT402`, exit 4 | P05-TS07 |
| 19b | minor | Stage-10b refusal has no code | `BROT509` (§9 step 10b, §14) | P05-TS13 |
| 19c | minor | Effect failures all `BROT101` | §9 step 10c: `BROT101`, `BROT102`, `BROT103`, `BROT401`, `BROT507` | P05-TS14 |
| 19d | minor | C4 footprint vs deny list on the quarantine destination | §9 stage 6 intro (deny list applies to deletion sources; destinations are brot-owned creations); §6.3 C4 (`plan.destinations`, `plan.git_admin`) | P05-TS01, TS03 |
| 19e | minor | "6b"/"6c" vs a list numbered 1–3 | §9 "Numbering": stages 1–10, steps `<stage><letter>`; all references renumbered | review check (no runtime test) |
| — | coverage | Rules with no fixture: FR-DEL-6, FR-DEL-8, FR-DEL-10, FR-DEL-12, FR-DEL-13, NFR-2 by phase; writes per refusal | §9.1 "May write" column; §9 "Network (NFR-2)" | P05-TS19, TS20, TS21, TS22 |

## Claude review (`2026-11-14-s9-claude.md`)

| # | Severity | Finding | Resolved at | Test |
|---|---|---|---|---|
| B1 | blocker | Contained registered objects bypass every gate | §9 step 6e (`BROT503`/`BROT508`); step 6d: a linked worktree registered as, or contained in, a `file`/`directory` plan is `BROT505` **(no triage decision for the linked-worktree part)** | P05-TS12, TS03 |
| B2 | blocker | `cleaning` cannot be left after an ordinary failure | §3.2 migration 3 `clean_claims` (prior status); §9 stage 10 "Release" and the point-of-no-return table; signals; step 10d preconditions; §8.3 recovery table; §6.2 stage-4 refusals for locked worktrees, submodules, checked-out branches; `update-ref` local delete; already-deleted remote branch finishes `cleaned`; remote recovery from local evidence; §6.3 C7 | P05-TS10, TS14, TS02, TS06, TS17 |
| B3 | blocker | One override flag clears every refusal and selects `--force` | §9.2 (Q-C option A: `--override <key>`, collected refusals, effect variant only for `dirty-tree`/`submodules`, cleared keys in `detail`); §9.7 | P05-TS07 |
| B4 | blocker | Worktree removal deletes files the check never saw | §6.2 (`git -c status.showUntrackedFiles=all worktree remove`; `hidden-changes`; `ignored-files`, Q-B); §9 step 10b (re-run check, re-walk, full manifest) | P05-TS11, TS13 |
| B5 | blocker | Cross-volume quarantine recovery not loss-free; `abandoned` leftovers; special files | §9.5 (Q-A option A: no copy path exists, so no manifest is needed); §8.3 `pending`-row table defines every case including both present and both absent; §9.5 purge removes empty `abandoned` item directories | P05-TS10, TS05 |
| B6 | blocker | `doctor --fix` cannot tell a crashed claim from a live one | §9 step 10a lock; §8.3 "Lock first"; `clean_claims.session_id`; step 10d preconditions; no new action name (§3.2) | P05-TS15 |
| B7 | blocker | Restore overwrites a new occupant; restore and purge crash states | §9.5 exclusive rename via `rustix`; containment check (`BROT509`); purge via `<n>.purging`; §8.3 `held`-row table | P05-TS05, TS10 |
| B8 | blocker | Remote URL not re-verified; backup ref overwritten; unpinned fetch | §6.2 one-push-URL rule (not overridable, re-checked in 10b); per-attempt backup refs; `GitFetchPinned` in step 10c, not in `check` | P05-TS06 |
| B9 | blocker | Mount points; unresolved deny entries; database, config, `.git` internals | §9 steps 6c and 6d; §13 "What the deny list protects" and "Mount points" | P05-TS03 |
| M1 | major | Commands against `cleaning`/`quarantined` objects undefined | §9.4 status-by-command table; restore and purge key on the `held` row; purge decides revival by `locate` | P05-TS16, TS09 |
| M2 | major | Stage 2 freshness gaps | §9 step 2c (`satisfied` blockers re-evaluated), 2e (type checks), 2b (missing parent reads as unknown, `BROT502`, nothing written; **no triage decision**), 2a (re-canonicalization, `BROT509`) | P05-TS04 |
| M3 | major | `--dry-run` writes in four cases; prompts at a TTY | §9.3; dry run is stage 8, before confirm (stage 9); unknown session not inserted; check commands not run; `--no-optional-locks` | P05-TS08 |
| M4 | major | Project config can weaken deletion | §13 project-config list (`hard` globally or per type, `quarantine-retention`, `worktree-disposable`, `evaluate.triggers`, `deny.unprotect`) | P05-TS19, TS05 |
| 1 | minor | "6b"/"6c" vs 1–3 | §9 "Numbering" | review check |
| 2 | minor | `BROT201` vs `BROT402` | §9 stage 7, §9.2 | P05-TS07 |
| 3 | minor | No code for a 10b refusal, a planning failure, a declined prompt | `BROT509` (step 10b); stage 5 underlying code (`BROT101`/`BROT102`/`BROT103`, exit 1); declined prompt `BROT205` (stage 9, §14 wording) | P05-TS13, TS20 |
| 4 | minor | `blocker eval` spelling | removed; §9 uses `blocker evaluate` only where needed | review check |
| 5 | minor | §2 diagram draws `clean` only from `ready` | §2 diagram (`clean` from `active` and `ready`) | review check |
| 6 | minor | Single-object exit code; `--fail-fast` absent | §9 intro **(no triage decision for `--fail-fast`)** | P05-TS20 |
| 7 | minor | `<n>` undefined; no unique live row | §9.5 (`<n>` = `quarantine_items.id`); §3.2 migration 3 `quarantine_items_one_live` | P05-TS24, TS05 |
| 8 | minor | `override` persists when 10b refuses; marker lifetime | §9.2 (a released attempt keeps its `override` action; `! overridden` while any `override` action exists) | P05-TS07 |
| 9 | minor | Stage-2 correction has no action; §10.4 liveness claim | §9 step 2g (`update` action, `detail.source = clean-stage-2`); step 2f and §10.4 (liveness shown, not written by clean; **no triage decision**) | P05-TS04 |
| 10 | minor | C4 cannot hold for `git worktree remove` | §6.3 C4 (`plan.git_admin`) | P05-TS01 |
| 11 | minor | `GitCli` environment, prompt, time limit, exit status | §6.2 "`GitCli` rules" (120 s limit **chosen without a triage value**) | P05-TS23 |
| 12 | minor | `depends_on` not consulted | §9.1 note | review check |
| — | coverage | P05 test-gap table (16 rows) | each row covered: 10b re-check TS13; effect failure TS14; `BROT508` guard TS09; crash recovery TS10; stage 3 TS04; contained objects TS12; override TS07; worktree TS11; local branch TS17; remote branch TS06; deny list TS03; dry run TS08; restore/purge TS05; stage 8 (now stage 9) TS20; modes TS19; batch TS20 | — |
| — | not assessed | P06 `PrintCommand` final status; `db prune`; `db import` foreign `held` rows | §6.2 cloud row; PROJECTS.md P06-TS05 and P03-T06. `db import` making foreign `held` rows actionable is **not resolved here** (P03 scope) | P06-TS05 |

## Resolved without a triage decision

These went in the safest direction (refuse, keep both copies, or change nothing):
- A linked worktree registered as, or contained in, a `file`/`directory` plan refuses with `BROT505` (§9 step 6d).
- A missing parent directory reads as unknown: the clean refuses with `BROT502` and writes nothing (§9 step 2b).
- Liveness in `object clean` is shown in the plan, never written (§9 step 2f, §10.4).
- `--fail-fast` and the single-object exit code (§9 intro).
- `GitCli` removes `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_COMMON_DIR`, `GIT_OBJECT_DIRECTORY`, `GIT_NAMESPACE`, and kills network calls after 120 s (§6.2).
- The fetch URL must equal the recorded URL as well as the single push URL (§6.2).
- A stale tracking ref of an already-deleted remote branch is deleted in the same `update-ref` transaction that backs it up, so recovery evidence stays consistent (§6.2).
- Non-overridable type-check keys where the triage was silent: `remote-url`, `checked-out`, `hidden-changes`, `unborn-head` (§9.2).
- Overridable refusals are collected and decided in stage 7, so one refusal message lists every key (§9.1, §9.2).
- `hard` mode reuses the quarantine capture and the purge procedure (§9.5); its removal inside the quarantine area is listed as a FR-DEL-3a departure (§9.7).
- "Both absent" recovery: `hard` claim is finished as `cleaned`; `quarantine` claim is released and the object becomes `gone`; a `held` row is marked `purged` with `missing` (§8.3).
- A `.brot-quarantine/` that exists but is not a real directory owned by the user refuses with `BROT509`; an `EXDEV` rename releases with `BROT101` (§9.5).
- `object register` of a new path, or a revival, inside a `cleaning` object's roots refuses with `BROT508` (§9.4).
- Recovery counts a path as absent only when its containing directory exists; otherwise `doctor --fix`, restore and purge report and change nothing (§8.3, §9.5).
- A `cleaning` object without a claim row ends as `active` with `needs_validation` set (§8.3).
- A `hard` deletion or purge whose removal fails ends as `held` + `quarantined` over the `<n>.purging` remainder; restore refuses a partial item (§9 step 10c, §9.5).
- Restore and purge `rmdir` emptied `<n>/`, `<obj-id>/` and `.brot-quarantine/` directories, so an empty quarantine directory never keeps blocking its parent (§9.5).
- With no database file, a dry run reports `BROT301` and creates nothing (§9.3).
- `GitCli` sets `LC_ALL=C` so the "couldn't find remote ref" match is stable (§6.2).

---

# Round 2 (reviews of `43a8531`)

Resolutions follow `2026-11-14-s9-triage-round2.md`. Round 2 adds a fourth owner decision, Q-D (the threat model, design §9.0), written with its working default and marked "Pending owner decision Q-D". Every row of the round-2 triage is fixed in the text; the threat model only labels the residual limits in §9.6.

## Codex review, round 2 (`2026-11-14-s9-codex-round2.md`)

| # | Severity | Finding | Resolved at | Test |
|---|---|---|---|---|
| B1 | blocker | The pinned fetch follows `remote.<name>.fetch` mappings | §6.2 remote-branch effect 1: `--refmap=`, fetch from the URL into the one tracking ref; verified by experiment (§6.2) | P05-TS06 |
| B2 | blocker | Two databases share a quarantine wrapper; `hard`/purge delete the whole wrapper | §9.5 "Quarantine areas" (`<area>/<machine_id>/<obj-id>/<n>/`, exclusive `<n>/`, component validation), `hard` and purge delete only the payload; §9 "Identifiers" | P05-TS05 |
| B3 | blocker | Worktree removal detached from the approved files and HEAD | §6.2 "Worktree effects" (capture, verify in the captured location, repair, remove, move back); step 10c table `GitWorktreeCapture`; §8.3 capture table worktree rows; §9.6 residual; verified by experiment (§6.2) | P05-TS11, TS25, TS10 |
| B4 | blocker | Backup ref in a partial clone lacks blobs | §6.2 "Partial clones" (`BROT504:partial-clone`, not overridable); §9.2 | P05-TS06, TS11 |
| B5 | blocker | `update-ref` follows a symbolic ref | §6.2 "Symbolic refs" and "Ref transactions" (`option no-deref`, `BROT504:symbolic-ref` at stage 4 and step 10b); verified by experiment | P05-TS17 |
| B6 | blocker | Remote addressed by name after its last check | §6.2 "Remote-branch effects" (push URL read once in step 10b, fetch and push to that value, never stored or logged); §9 step 10b | P05-TS06 |
| B7 | blocker | Deny entries not fully resolved | §9 step 6d (written and fully resolved form); §13 "What the deny list protects" | P05-TS03 |
| B8 | blocker | Same-device bind mount passes `st_dev` | §9 step 6c (mount table, `STATX_MNT_ID` on Linux, unreadable table refuses, repeated in destructive traversal); §13 "Mount points"; §18 V12 | P05-TS03, TS05 |
| B9 | blocker | Recovery promotes an unverified capture to `held` | §3.2 migration 3 (`verified_at`, expected identity, manifest hash); §9.5 "Capture, then verify"; §8.3 capture table; §9.6 guarantee | P05-TS10, TS13 |
| B10 | blocker | A free lock does not prove a destructive child has stopped | §6.2 `GitCli` rules (inherited lock descriptor, process-group kill, reap before release); §9 step 10a, "Signals"; §8.3 "Lock first"; §18 V13 | P05-TS15, TS10 |
| B11 | blocker | Crash before the quarantine area exists leaves a permanent claim | §3.2 migration 3 (parent path and identity, mount root); §8.3 "When evidence is unavailable" ("original present" alone proves no capture) and capture-table row 2 | P05-TS10 |
| M1 | major | A read-only SQLite open can create `-wal`/`-shm` | §9.3 restated (registry contents, action log, git, file tree; sidecars not counted) | P05-TS08 |
| M2 | major | Local git calls can lazily fetch | §6.2 `GitCli` rules (`GIT_NO_LAZY_FETCH=1`); §9 "Network"; §9.3; C5 | P05-TS08, TS21, TS23 |
| M3 | major | Crash after restore/purge commit leaves empty directories | §9.5 "Empty directories"; §8.3 "Empty directories" sweep; step 10e | P05-TS10, TS05 |
| C1 | minor | C4 forbids paths the effects must touch | §6.3 C4 (captures mapping, removals, creations, git footprint) | P05-TS01 |
| C2 | minor | Contradictory no-claim rules; "pending row missing" uncovered | §8.3 "Missing rows" table (three rows); the contradictory sentence removed; step 10d defers to it | P05-TS14, TS10 |
| C3 | minor | P05-TS06 expects the wrong code | P05-TS06: `BROT504:remote-url` at stage 4, `BROT509` at step 10b | P05-TS06 |
| — | coverage | Round-1 findings not fully resolved (11 rows) | each closed through B1–B11, M1–M3, C1 above | TS03 (bind mounts), TS10/TS13 (replacement + crash, fresh area), TS15 (orphan child), TS05/TS10 (wrapper collisions, post-commit cleanup), TS17 (symbolic substitution), TS06 (mappings, endpoint changes), TS11 (post-check `.env`, HEAD after backup), TS06 (filtered history), TS08 (`-shm`, lazy fetch), TS01 (footprint) |

## Claude review, round 2 (`2026-11-14-s9-claude-round2.md`)

| # | Severity | Finding | Resolved at | Test |
|---|---|---|---|---|
| B1 | blocker | "Evidence unavailable" never ends | §8.3 "When evidence is unavailable" (mount root recorded; missing directory on a mounted volume counts as absent; original's parent as the containing directory); `--assume-lost` (§8.3, §12, §9.4) | P05-TS10, TS26, TS05 |
| B2 | blocker | Paused rebase passes; autostash destroyed | §6.2 worktree check `operation-in-progress` (not overridable); §9.2 | P05-TS11 |
| B3 | blocker | Short-name push deletes a same-named tag | §6.2 remote-branch effect 3 (full-ref push); §9.7 departure from FR-DEL-7; verified by experiment | P05-TS06 |
| B4 | blocker | Same-device bind mount | as Codex B8 | P05-TS03 |
| M1 | major | Root ctime changes on rename | §9.5 "Capture, then verify" (root ctime excluded after capture; step 10b still compares it) | P05-TS13 |
| M2 | major | Deny entries use the wrong function | as Codex B7 | P05-TS03 |
| M3 | major | Failure between capture and verification releases with the item moved | step 10c "Move back"; effect table; §8.3 unverified-capture row | P05-TS13, TS10 |
| M4 | major | Lock directory not tied to the database | §9 "Identifiers" and step 10a (`<db-dir>/locks/`); §13 paths table | P05-TS15 |
| M5 | major | Children-first dead-ends; leftover directories; same-path deadlock; TS12 contradicts 6e | step 6e exceptions 1 and 2; step 10d (same-path objects end `cleaned`); `quarantine purge <id>…` (§9.5, §12, §9.4); "Empty directories" on every exit path; P05-TS12 corrected | P05-TS12, TS05 |
| M6 | major | Step 6e matches stored strings | step 6e matching by `(st_dev, st_ino)` and canonical path | P05-TS12 |
| M7 | major | Purge revives without a registration | §9.5 purge (`cleaned` unless a registration after `moved_at`); §2 diagram; §8.3 `held` table | P05-TS05 |
| M8 | major | `checked-out` misses a rebase in another worktree | §6.2 local branch (`rebase-merge/head-name`, `rebase-apply/head-name`, `BISECT_START`) | P05-TS17 |
| M9 | major | Nested linked worktree in a worktree plan | step 6d (every `.git` file below the root of any plan) | P05-TS03 |
| M10 | major | `hidden-changes` refuses sparse checkouts; `remote-url` refuses `pushInsteadOf` | §6.2 (`skip-worktree` only for paths on disk; normalized host-and-path URL comparison) | P05-TS11, TS06 |
| M11 | major | Fetch recurses into submodules; tracking ref survives in single-branch clones | §6.2 (`--no-recurse-submodules`; `GitTrackingRefDelete`); C7; verified by experiment that a push to a URL leaves the tracking ref | P05-TS06 |
| M12 | major | `doctor --fix` marks unmounted objects `gone` | §8.3 step 1, §2 "Existence never overrides intent", §9.4 reconciliation row; PROJECTS.md P03-T04 (code fix in P03 separately) | P03-T04 (P03 test), P05-TS18 |
| m1 | minor | Contradictory no-claim sentences | §8.3 "Missing rows" (one rule) | P05-TS14 |
| m2 | minor | TS06 vs step 10b code | as Codex C3 | P05-TS06 |
| m3 | minor | `<n>` in the dry-run plan | §9.3 last bullet; C5 | P05-TS08 |
| m4 | minor | SQLite creates `-shm`/`-wal` on read-only open | as Codex M1 | P05-TS08 |
| m5 | minor | Claim present, `pending` row missing has no rule; §14 `BROT508` omits 10d | §8.3 "Missing rows"; §14 `BROT508` | P05-TS14 |
| m6 | minor | Purge has no branch for `<n>.purging/`; window delays the retry | §9.5 purge (remainders retried regardless of age; `<n>.purging/` handled); §9.4 | P05-TS05 |
| m7 | minor | `doctor --discover` does not find files | §9.6 reworded (worktrees and local branches only) | review check |
| m8 | minor | Unprotecting a repo root leaves its git dir denied | step 6d and §13 (unprotecting a root covers its git directory) | P05-TS03 |
| m9 | minor | "Its base" undefined | §6.2 local branch "base" definition **(no triage decision)** | P05-TS17 |
| m10 | minor | `BROT501`/`BROT502` widened meanings, hint | §14 rows (meaning from P05; separate hint for the behind case; no renumbering) | review check |
| m11 | minor | `EXDEV` with equal `st_dev` can never quarantine | §9.5 "Quarantine areas" (fall back to the beside-item area after updating the `pending` row) | P05-TS05 |
| m12 | minor | Limits missing (`--force` after 10b; ignored file after 10b) | §9.6 residual items | P05-TS27 |
| m13 | minor | 10a does not catch an object registered since 6e | step 10a item 1 (set comparison) | P05-TS09 |
| m14 | minor | Hand-deleted worktree has no pipeline path | §6.2 worktree row (stale-entry plan), step 10c `GitWorktreeRemove`, §9.4, stage 1, migration 3 `prior_status` `gone`, §8.3 "Other claims" | P05-TS25 |
| m15 | minor | §17 NFR-2 row | §17 | review check |
| — | coverage | Round-1 findings not fully resolved (15 rows) | each closed through the rows above | TS03, TS05, TS06, TS08, TS10–TS15, TS17 as listed in the rows |

## Experiments run for round 2

Run once on macOS with Apple git 2.54.0, in scratch repositories under the session scratchpad.

| Claim | Command | Result |
|---|---|---|
| A moved linked worktree can be repaired and removed (branch checked out) | `mv wt q/m1/9/1/wt`; `git worktree repair q/m1/9/1/wt`; `git -c status.showUntrackedFiles=all worktree remove q/m1/9/1/wt` | repair exit 0 (prints `repair: gitdir incorrect: …`), `worktree list` shows the moved path, no longer `prunable`; remove exit 0; administrative entry gone; branch `wtb` kept |
| Same, detached HEAD; moving back | the same with `--detach`; `mv` back; `git worktree repair <original>` | works; after a repair at the captured path, the entry reads `prunable` until a second repair at the original path |
| Git works in the captured directory before `repair` | `git -C <captured> status --porcelain=v2 --untracked-files=all --ignored=matching` with `GIT_OPTIONAL_LOCKS=0 GIT_NO_LAZY_FETCH=1` | exit 0; correct output |
| A dirty captured worktree is still refused | `git worktree remove <captured>` with an untracked file | exit 128, "contains modified or untracked files" |
| `--refmap=` disables extra mappings | extra `+refs/heads/topic:refs/heads/saved`; fetch by name, then `fetch --refmap= --no-tags --no-recurse-submodules <url> +refs/heads/topic:refs/remotes/origin/topic` | by name: `saved` force-updated; with `--refmap=` and the URL: no ref changed |
| `option no-deref` | `refs/heads/topicx` symbolic to `refs/heads/valuable`; `delete refs/heads/topicx <sha>` with and without `option no-deref` | without: `valuable` deleted; with: only `topicx` deleted |
| Full-ref push with a same-named tag | `git push --force-with-lease=refs/heads/v1:<sha> <url> :refs/heads/v1` with `refs/tags/v1` present; repeated after the branch vanished | deletes only the branch; second run rejected (`stale info`, exit 1), tag kept |
| Push to a URL and the tracking ref | the push above | `refs/remotes/origin/v1` still present afterwards |

## Resolved in round 2 without a triage decision

- A new non-overridable key name, `BROT504:symbolic-ref`, for the triage's symbolic-ref refusal (§6.2, §9.2).
- The local branch's base: the upstream remote's `HEAD` target, else the primary worktree's HEAD; with neither, only the "on a remote" test (§6.2).
- A worktree capture that verified but was not yet removed is moved back and released by recovery, not finished (§8.3).
- Same-path objects of another type pass step 6e only when not `keep`, blocked or `needs_validation` (§9 step 6e).
- `--assume-lost` requires `--reason`, never deletes or moves a file, and sets the status from `locate` (`active` with `needs_validation`, or `gone`) (§8.3).
- `object restore` also settles a crashed claim's `pending` row, verified or not (§9.5).
- The stale-entry plan for a `gone` worktree checks only `locked` and `operation-in-progress` (§6.2).
- A purge that finds an item missing on a mounted volume ends it as "missing" (§9.5).
- `assume-unchanged` entries still always refuse; only `skip-worktree` is limited to existing paths (§6.2).

## States that only a person can end

- A non-empty brot-owned quarantine directory with no row (only possible after an outside edit) is reported by every `doctor` run and never deleted; while it exists, step 6d refuses a clean of its parent.
- After `--assume-lost`, an item left in a brot-owned directory stays there, reported, until a person moves or deletes it.
- A `<n>.purging/` remainder that cannot be deleted (for example `EACCES`) stays `held` and is retried; `--assume-lost` can end the row, but the files stay until a person fixes the cause.
