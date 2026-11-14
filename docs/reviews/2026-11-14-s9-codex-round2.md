**Gate result: BLOCKED.** Reviewed `43a8531f53fc350e085a293b20ab0478d101eb0b`, including `24d1f5a..HEAD`, all requested dependencies, both round-1 reviews, the triage, and the resolution map. The repository remains unchanged.

**Model:** GPT-6, Codex. Exact serving variant is not exposed.

These are design findings. The scenarios below are reasoned execution traces, supported where relevant by upstream documentation and source. They are not reproduced implementation bugs.

**B1 — Blocker: the pinned fetch can overwrite an unrelated local branch**

**Location/rule:** §6.2, remote-branch effect 1: “fetches the one ref and nothing else.” [design.md:446](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:446). Violates FR-DEL-1, FR-DEL-6 and contract C4’s restriction to planned resources.

An explicit fetch refspec does not disable the remote’s configured mappings. Git can opportunistically update additional destinations through `remote.<name>.fetch`; `--refmap=` disables those mappings. [Git fetch documentation](https://git-scm.com/docs/git-fetch#Documentation/git-fetch.txt---refmapltrefspecgt), [Git implementation](https://github.com/git/git/blob/v2.54.0/builtin/fetch.c#L483-L508).

**Scenario:** An unchecked-out local branch `saved` contains unique commit B. The remote has an additional mapping `+refs/heads/topic:refs/heads/saved`. Brot fetches `topic` at A using the specified command. Git updates both the planned tracking ref and `saved`, replacing B with A. Brot backs up only A. Later garbage collection can discard B.

**Change/test:** Add an empty `--refmap=` and explicitly constrain every ref update. Extend P05-TS06 with additional forced mappings into local branches, tags and backup refs. Assert that unrelated refs remain unchanged.

**B2 — Blocker: quarantine wrapper reuse can delete another database’s held item**

**Location/rule:** §9.5 uses `<obj-id>/<n>/<basename>`, accepts an existing user-owned `.brot-quarantine/`, and deletes the whole `<n>/` wrapper in hard mode and purge. [design.md:760](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:760). FR-DEL-6 and §9.6 prohibit deleting unapproved resources.

The text never requires `<obj-id>/<n>/` to be exclusively created, empty, or associated with this database. Object IDs and quarantine row IDs are unique only within one database. `BROT_DB` permits multiple databases using the same quarantine locations.

**Scenario:**

1. Database A holds `old.txt` at `.brot-quarantine/1/1/old.txt`.
2. Database B uses the same numeric IDs to hard-clean `new.txt` from the same parent.
3. Its exclusive rename into `.brot-quarantine/1/1/new.txt` succeeds because that filename is free.
4. Hard mode renames and recursively deletes wrapper `1/1`, destroying A’s held `old.txt` too.

**Change/test:** Require a registry-specific namespace and an exclusively created attempt directory. Validate every directory component without following symlinks. Never recursively delete co-resident entries outside the approved payload. Add a P05-TS05 fixture using two `BROT_DB` databases with colliding IDs and different basenames.

**B3 — Blocker: worktree removal is still detached from the approved files and HEAD**

**Location/rule:** §6.2 verifies HEAD when creating the backup, then separately runs `git worktree remove`. §9.6 says removal thereafter relies on Git refusing changes. [design.md:423](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:423), [design.md:443](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:443). Relevant rules: FR-DEL-4, Q-B, and the retained-HEAD guarantee.

Neither the brot lock nor the completed reference transaction prevents another Git process from changing the worktree. Git itself checks cleanliness and subsequently performs recursive removal; that is another check-to-delete interval. [Git worktree implementation](https://github.com/git/git/blob/v2.54.0/builtin/worktree.c#L1240-L1335).

**Scenarios:**

- Brot pins detached HEAD A. Another agent commits B after that transaction, leaving a clean worktree. Removal succeeds and deletes B’s private HEAD and reflog. Only A is backed up; B can later be garbage-collected.
- After step 10b, another process creates an ignored `.env` outside the disposable list. Plain worktree removal deletes it without the `ignored-files` override. An untracked file created after Git’s own cleanliness check has the same problem.

**Change/test:** Specify an isolation or recoverable capture protocol covering both worktree contents and private Git state through removal. A further pathname check alone is insufficient. Extend P05-TS11/TS13 with changes after backup creation and after Git’s final cleanliness check, including a new ignored `.env`.

Q-B’s working default does not provide its stated protection as written.

**B4 — Blocker: a backup ref does not guarantee that the retained history exists locally**

**Location/rule:** §6.2 backs up the fetched SHA; §9.6 calls the backup ref the recoverability guarantee. [design.md:431](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:431). FR-DEL-7 requires retained history sufficient to restore a deleted remote branch.

The fetch inherits partial-clone filtering. Git documents that `remote.<name>.partialclonefilter` applies to fetches, and that partial clones deliberately omit objects. [Git configuration documentation](https://git-scm.com/docs/git-config#Documentation/git-config.txt-remotenamepartialclonefilter), [Partial-clone documentation](https://git-scm.com/docs/partial-clone).

**Scenario:** A blob-filtered clone has never fetched `topic`. Brot’s fetch obtains its commit and trees while omitting unique blobs. Brot creates the backup ref and deletes the remote branch. The server later garbage-collects that history. The local backup ref still resolves, but the missing file contents cannot be recovered or pushed back.

**Change/test:** Require a complete, independently retained local object closure before the remote delete. Materialize missing objects during the permitted cleanup phase, or refuse incomplete repositories. Extend P05-TS06 with a filtered clone, then remove the remote’s retained objects and verify restoration with lazy fetching disabled.

**B5 — Blocker: the local reference transaction can delete a different branch through a symbolic ref**

**Location/rule:** §6.2 specifies `delete refs/heads/<name> <sha>` without disabling symbolic-reference following. [design.md:433](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:433). FR-DEL-6 and C4 restrict deletion to the registered branch.

Git follows symbolic references unless `--no-deref` or the corresponding stdin option is used. Comparing the old SHA does not identify which reference is deleted. [Git update-ref documentation](https://git-scm.com/docs/git-update-ref).

**Scenario:** After step 10b, another process replaces `refs/heads/topic` with a symbolic reference to `refs/heads/valuable`. Both resolve to approved SHA A. The transaction’s old-value comparison passes and deletes `valuable`, although only `topic` was approved.

**Change/test:** Make exact-reference deletion non-dereferencing and specify how symbolic branch and tracking refs are refused. Extend P05-TS17 with a same-SHA symbolic-reference substitution immediately before the transaction. Verify that the referent survives.

**B6 — Blocker: the remote endpoint remains mutable after its final check**

**Location/rule:** §6.2 says the one-push-URL rule “pins the name to the recorded repository,” but execution still addresses `<remote>` by name. Step 10b is the last check. [design.md:454](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:454). Relevant rules: FR-DEL-6, FR-DEL-7 and exact locator identity.

**Scenario:** Step 10b validates remote repository A. Fetch obtains A’s `topic` at SHA S and creates its backup. Another agent changes the named remote to repository B before push. B also has `topic` at S. The lease passes and brot deletes B’s branch.

The lease protects the commit value, not repository identity.

**Change/test:** Execute against an immutable, in-memory snapshot of the validated endpoint and necessary transport configuration. Credential stripping for storage must not force execution to re-read mutable routing. Extend P05-TS06 with endpoint changes after step 10b and between fetch and push.

**B7 — Blocker: deny-list canonicalization fails for a final-component symlink**

**Location/rule:** Step 6d canonicalizes deny entries using the `file` locator function. That function explicitly leaves the final component unresolved. [design.md:89](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:89), [design.md:651](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:651). Violates FR-DEL-3/3a and §13’s promised alias protection.

**Scenario:** `~/.ssh` is a symlink to `/Vault/ssh`. Both retained forms of the deny entry remain `~/.ssh`, because its final component is not followed. A registered file `/Vault/ssh/private-key` matches neither form. Hard cleanup deletes the protected key without any deny-list edit.

**Change/test:** Deny-entry normalization must retain both the written pathname and the fully resolved target, including a final symlink. Keep object-locator behavior separate. Strengthen P05-TS03 with a symlinked `~/.ssh` prefix and a final-component symlink in `deny.paths`. The existing symlinked-HOME fixture should expose the same algorithmic conflict if constructed literally.

**B8 — Blocker: `st_dev` comparisons do not enforce the stated mount-point prohibition**

**Location/rule:** Step 6c detects mounts only through differing device IDs; hard deletion and purge repeat that device-boundary rule. [design.md:650](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:650), [design.md:769](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:769). §13 says mount points always refuse.

A same-filesystem bind mount can retain the same device ID. Linux distinguishes mount identity from device identity and provides traversal restrictions that explicitly include bind mounts. [Linux statx documentation](https://man7.org/linux/man-pages/man2/statx.2.html), [Linux openat2 documentation](https://man7.org/linux/man-pages/man2/openat2.2.html).

**Scenario:** A directory being cleaned contains a writable bind mount of a protected directory on the same filesystem. Device comparisons pass, and `realpath` does not expose the bind mount’s source pathname. Recursive hard deletion or purge enters the mount and deletes protected files. A later failure removing the mount point cannot recover them.

**Change/test:** Detect and prohibit mount crossings independently of `st_dev`, including during destructive traversal. Add same-device bind-mount fixtures to P05-TS03/TS05. Existing different-device fixtures do not catch this.

**B9 — Blocker: recovery makes an unverified capture eligible for ordinary purge**

**Location/rule:** §9.5 requires verification *after* capture, but §8.3 promotes an existing item to `held` using pathname presence alone. Migration 3 stores neither expected identity nor verification completion. [design.md:576](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:576), [design.md:761](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:761). Violates §9.6’s captured-identity guarantee.

**Scenario:** Step 10b approves file A. Another process replaces it with valuable file B before capture. Brot renames B into quarantine and crashes before verification. Doctor sees the item, promotes it to ordinary `held`, and starts retention. Purge subsequently deletes B, although B never passed capture verification.

The explicit mismatch-and-failed-rollback path also creates an ordinary, purgeable `held` row for an unapproved capture.

**Change/test:** Persist enough expected identity and manifest information to validate recovery, or introduce an unverified recovery state that automatic purge cannot delete. Distinguish successful verification from mere capture. Extend P05-TS10 with replacement plus crash between rename and verification; require B to remain protected. Extend TS13 through later purge eligibility after failed rollback.

Q-A removes copying, but does not remove this need for durable verification evidence.

**B10 — Blocker: a free parent-process lock does not prove that its destructive child has stopped**

**Location/rule:** §8.3 treats a free object lock as permission to recover; §9 says a crash frees that lock. `GitCli` executes mutating subprocesses. [design.md:566](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:566), [design.md:689](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:689).

The design does not require mutating children to retain the lock or terminate before recovery becomes possible. Rust’s child-process abstraction does not automatically terminate a child when its handle is dropped. [Rust Child documentation](https://doc.rust-lang.org/std/process/struct.Child.html).

**Scenario permitted by that omission:** Brot starts worktree removal and is killed while Git continues. Doctor acquires brot’s released lock and releases the claim because the worktree is still present. A new blocker or `keep` operation now succeeds. The orphaned Git process continues deleting the protected worktree.

**Change/test:** Define lock ownership for the entire mutating process lifetime, including descendants and timeout handling. Recovery must establish that every destructive child has stopped. Extend P05-TS10/TS15 by killing only brot while a mutating child remains paused, then attempt recovery and guarded writes.

**B11 — Blocker: a crash before creating a new quarantine area leaves a permanent claim**

**Location/rule:** Step 10a records the claim before filesystem effects. §8.3 says missing quarantine containing directories make evidence unavailable and nothing changes. [design.md:568](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:568), [design.md:668](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:668). Conflicts with §9.6’s guarantee that a claim always ends.

**Scenario:** This is the first quarantine operation beside an item on another volume. Step 10a commits. Brot crashes before creating `.brot-quarantine/`. The original and its mounted parent remain intact. Doctor refuses recovery because the quarantine area does not exist. Repeated doctor runs cannot change that evidence, while clean, restore and guarded writes refuse `cleaning`.

**Change/test:** Distinguish an area never created from unavailable evidence. Record and verify the relevant parent/volume identity, then recognize absence through that existing parent. Add a P05-TS10 fixture with no pre-existing quarantine area and a crash immediately after claim commit. Require release without manually creating directories.

**M1 — Major: opening SQLite read-only does not establish “writes nothing anywhere”**

**Location/rule:** §9.3: “The database opens read-only.” [design.md:721](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:721). FR-DEL-5 prohibits dry-run side effects.

**Scenario:** A WAL-mode database lacks its sidecars, and its directory is writable. A normal read-only SQLite connection can create `-wal` and `-shm` files. SQLite explicitly documents this read-only opening case. [SQLite WAL documentation](https://www.sqlite.org/wal.html#read_only_databases).

**Change/test:** Specify a genuinely non-writing SQLite access path, with a refusal when safe observation is unavailable. Do not declare a live database immutable merely to suppress writes. Extend P05-TS08 to cover missing sidecars and attempted or transient filesystem writes, including `-shm`.

**M2 — Major: read-only Git calls can still fetch objects and write repository state**

**Location/rule:** §9.3 relies on `GIT_OPTIONAL_LOCKS=0`; §9.1 restricts networking to named phases. [design.md:727](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:727). Relevant rules: FR-DEL-5 and NFR-2.

**Scenario:** A filtered, incompletely materialized worktree requires a promised tree or blob during a status inspection. Git lazily fetches it and writes objects during the purportedly local check, including under dry run. Suppressing optional locks does not disable lazy fetching. Git provides a separate `--no-lazy-fetch` option. [Git documentation](https://git-scm.com/docs/git#Documentation/git.txt---no-lazy-fetch).

**Change/test:** Disable lazy fetching for every local-only phase and refuse when necessary objects are unavailable. Add real partial-clone fixtures to P05-TS08/TS21. Recording only top-level port calls will miss Git’s internal subprocess fetch.

**M3 — Major: completed restore/purge cleanup is not recoverable after a crash**

**Location/rule:** §9.5 commits the final database transition and *then* removes empty quarantine directories. [design.md:767](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:767). The stated purpose is that an empty quarantine directory “never keeps blocking” its parent.

**Scenario:** Restore commits `restored`, then crashes before its `rmdir` operations. The empty `.brot-quarantine/` hierarchy remains. Doctor handles `cleaning` objects and `held` rows; purge additionally handles `abandoned` rows. Neither cleans this completed row’s directories. Step 6d indefinitely refuses cleanup of the parent.

**Change/test:** Add idempotent cleanup for completed attempts, preserving ownership checks and non-empty directories. Extend P05-TS10 with crashes after the restore/purge transaction but before each cleanup operation.

**C1 — Minor: contract C4 excludes paths that the specified effects necessarily modify**

**Location/rule:** C4 permits removed paths only inside `plan.roots` and restricts other Git changes to the enumerated administrative paths. [design.md:474](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:474).

**Scenario:** A correct hard clean removes the captured item from quarantine, outside its original root. A correct fetch also writes downloaded Git objects and normally `FETCH_HEAD`, outside C4’s listed administrative paths. The literal contract rejects these intended effects.

**Change/test:** Define the permitted captured-source mapping and complete Git footprint explicitly. Keep the restrictions narrow enough to catch B1 and B2. Update P05-TS01/TS02 accordingly. This part of Codex 19d and Claude minor 10 remains incomplete.

**C2 — Minor: recovery instructions contradict each other and omit a stated failure state**

**Location:** §8.3 first says a claim-less `cleaning` object is “never changed,” then says to make it `active` with validation required. Step 10d directs missing-row failures to that same no-claim rule. [design.md:567](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:567), [design.md:684](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:684).

**Scenario:** P05-TS14 removes only the `pending` quarantine row. The claim still exists, so the no-claim rule does not apply. No recovery-table row covers this combination. For an actually missing claim, the two prose rules prescribe opposite outcomes.

**Change/test:** Remove the contradictory instruction and specify separate outcomes for missing claim, missing quarantine row, and both missing. Make TS14 assert each combination independently.

**C3 — Minor: the remote-change test expects a different error from the design**

**Location:** P05-TS06 expects `BROT504:remote-url` for a URL change between planning and step 10b. Step 10b prescribes `BROT509` for a newly encountered refusal key. [PROJECTS.md:251](/Users/stevemorin/c/bitrot-sanitation-s9fix/PROJECTS.md:251), [design.md:669](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:669).

**Scenario:** Change the URL after stage 5. An implementation following step 10b fails the named acceptance test despite refusing safely.

**Change/test:** Use `BROT504:remote-url` for the initial type refusal and `BROT509` for the execution-time change, or explicitly choose another consistent distinction.

The remaining mechanical checks passed: referenced stages and steps exist; object status spellings and table/column names match §§2–3; every used error code is catalogued. Comparing the catalog with `24d1f5a`, no existing code was removed or renumbered; `BROT509` is the sole addition. P05 task and test IDs are unique. The semantic conflicts above remain.

**Round-1 findings not fully resolved**

References below use the original reviewers’ finding numbers. Test assessments concern the written test specifications; none is implemented yet.

| Round-1 finding | Remaining issue | Would the named tests catch it? |
|---|---|---|
| Codex 1; Claude B4 | Worktree deletion remains unbound after verification; same-device mounts evade the mount test. B3, B8. | TS03 lacks same-device bind mounts. TS11/TS13 do not require changes after Git’s final check or after HEAD backup creation. |
| Codex 4; Claude B5 | Rename recovery still lacks evidence that capture verification completed; a never-created area dead-ends. B9, B11. | TS10 prescribes promotion after capture but does not combine replacement with interruption before verification, or require a fresh absent area. |
| Codex 6; Claude B6 | The lock does not account for an orphaned mutating child. B10. | TS15 pauses the parent, rather than killing it while its child continues. |
| Codex 7; Claude B7 | Wrapper ownership and interrupted final cleanup remain incomplete. B2, M3. | TS05 tests same-item exclusion and successful cleanup. TS10 does not cover post-commit cleanup interruption or cross-database wrapper collisions. |
| Codex 8 | The new transaction follows symbolic refs. B5. | TS17 tests changed SHAs, not a same-SHA symbolic-reference substitution. |
| Codex 9; Claude B8 | Configured fetch mappings and post-check endpoint changes remain dangerous. B1, B6. | TS06 tests pruning and URL changes before verification, not these cases. |
| Codex 10; Claude B4 | Q-B protects already-observed ignored files, but misses later ignored files. B3. | TS11’s existing `.env` fixture does not catch post-check creation. |
| Codex 11 | HEAD can advance after backup creation; retained refs can also lack required objects. B3, B4. | TS11 covers stale tracking refs at a fixed HEAD. TS06 lacks filtered-history recovery. |
| Codex 14; Claude M3 | Read-only adapter behavior remains incomplete. M1, M2. | TS08 omits `-shm` creation and lazy fetching; after-state comparisons can miss transient writes. |
| Claude B2 | Ordinary release is fixed, but crash recovery still has a fresh-area dead end. B11. | TS10 needs the explicit first-use fixture. |
| Codex 19d; Claude minor 10 | The revised footprint contract still contradicts required effects. C1. | Literal TS01 enforcement should expose it; the contract itself needs correction. |

Other mapped round-1 findings are resolved at the design/test-specification level under the stated working defaults. In particular, exclusive restore publication, prior-status release, per-attempt backup names, `keep` precedence, scoped overrides and PR-specific postconditions are materially improved.

Q-A’s no-copy approach can be made safe after the quarantine ownership and recovery changes above. Q-B cannot deliver its promised protection through the current worktree-removal protocol. I found no independent safety blocker in Q-C’s named-key policy. The recorded requirement departures still await their stated owner decisions.

**What could not be assessed**

No section-9 implementation exists, so adapter behavior and executable recovery guarantees remain unverified. Read-only scope prevented mutation-based reproduction in throwaway repositories. Linux mount behavior, filesystem crash durability, macOS exclusive-rename support, Trash integration, and real remote failure handling were not exercised. The proposed tests must establish those properties; a process-kill test alone cannot establish power-loss durability.

Open blockers: 11

Codex session ID: 01a1d949-0513-7512-91cf-a331f29e67a4
Resume in Codex: codex resume 01a1d949-0513-7512-91cf-a331f29e67a4
