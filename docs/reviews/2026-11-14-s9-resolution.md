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
