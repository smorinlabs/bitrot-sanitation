**(1) INSIDE-the-model findings — gate BLOCKED**

Reviewed `be857af7d86eb45d87c78c57b07b492edea646e4` on `docs/p05-s9-design-fixes`. The worktree remains clean. These are design findings and reasoned execution traces, except for the read-only URL-rewrite probe identified below.

**B1 — INSIDE · Blocker: ordinary work can still create an unretained worktree HEAD after verification**

**Location:** [§6.2, worktree effects 3–6](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:464); [§9.6](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:866). The guarantee says every removed worktree HEAD “stays reachable under an immutable” backup ref. The residual limits explicitly allow ordinary processes to continue writing through an open directory.

**Scenario:**

1. Brot backs up detached HEAD A, captures the worktree and verifies it.
2. Another agent already running in that directory commits B after verification.
3. The tree is clean, so plain `git worktree remove` succeeds.
4. Removal discards the private HEAD and reflog. Brot retained A, not B. B can subsequently be garbage-collected.

Likewise, an ordinary writer can create an ignored, non-disposable `.env` after captured-location verification. Plain removal deletes it without the `ignored-files` override.

These require no deliberate racer. Documenting them as residuals does not satisfy this review’s inside-model data-loss gate.

**Change/test:** Keep the captured worktree and its private Git state recoverable, or specify an enforceable condition under which destructive removal is permitted. Extend P05-TS11/TS25 with a detached commit and a non-disposable ignored file created **after captured-location verification**. TS27 currently asserts some losses instead of preventing them.

**B2 — INSIDE · Blocker: worktree removal and repair do not have the crash semantics the recovery table assumes**

**Location:** [§6.2, effects 4–7](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:465); [§9, step 10c](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:747); [§8.3 capture recovery](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:611). The text says, “If git refuses, nothing was deleted,” and places the point of no return at exit 0.

Git recursively removes files before returning. It also attempts to delete the administrative entry even when recursive removal failed. A nonzero exit therefore does not establish rollback safety. [Git removal implementation](https://github.com/git/git/blob/v2.54.0/builtin/worktree.c#L1276-L1338).

**Scenario:**

1. Capture, verification and repair succeed.
2. Removal deletes some files, encounters `EACCES`, deletes the administrative entry and returns an error.
3. Brot moves the incomplete tree back.
4. `git worktree repair <original>` cannot reconstruct the deleted entry. Doctor’s “original present, item absent” rule nevertheless releases the claim.
5. The object is active with a broken worktree. Restore has no live row, clean cannot inspect the repository, and `--assume-lost` no longer applies.

Two additional uncovered boundaries have the same administrative-recovery problem:

- A crash after move-back but before the second repair causes doctor to release without repairing the backlink.
- Ordinary `git worktree prune` during capture can delete the entry. Contrary to §9.6, `repair` does not recreate a missing repository entry. [Git repair implementation](https://github.com/git/git/blob/v2.54.0/worktree.c#L739-L860).

**Change/test:** Persist administrative-entry identity and operation phase. Preserve enough private state to recover partial removal. Protect the entry from pruning while captured, and finish interrupted repair before releasing. P05-TS10/TS25 need failures **inside** removal, interruption between the two linking-file writes, interruption after move-back, and concurrent prune. Their current before/after subprocess cases do not cover these states.

**B3 — INSIDE · Blocker: HEAD-only backup omits live private worktree refs**

**Location:** [§6.2 worktree checks and backup rule](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:434). The retained object is “`GitBackupRef` (HEAD).” The operation-in-progress refusal checks specific marker files.

Worktrees can also contain private refs under `refs/worktree`, `refs/rewritten` and `refs/bisect`. They are not shared repository refs. [Git worktree reference rules](https://git-scm.com/docs/git-worktree#_refs).

**Scenario:**

1. A clean worktree has HEAD A and a private `refs/worktree/saved` pointing to unique commit B.
2. No listed operation marker exists. Every check passes.
3. Brot backs up A and removes the worktree’s administrative directory.
4. The private ref disappears. B has no retained reference and can be garbage-collected.

**Change/test:** Refuse unpreserved private refs, or retain their targets under immutable shared backup refs before deletion. Add a P05-TS11 fixture with a private ref and no operation marker. The paused-rebase fixture catches the autostash case, not this case.

**B4 — INSIDE · Blocker: URL normalization identifies distinct repositories as equivalent**

**Location:** [§6.2 remote-branch check](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:436): “Normalizing keeps the host and the path only,” removing the user, scheme and `.git` suffix. Relevant requirements are FR-DEL-6/7 and the exact locator rule.

**Scenario:**

1. The recorded repository is `alice@host:project.git`.
2. Before cleanup, an ordinary configuration change selects `bob@host:project.git`.
3. Both normalize to the same host and path.
4. Both repositories contain `topic` at the same SHA.
5. Brot fetches and deletes Bob’s branch. The lease protects the SHA, not repository identity.

Similarly, arbitrary servers can serve distinct repositories at `/project` and `/project.git`. Git does not define the proposed normalization as repository equivalence. [Git URL syntax](https://git-scm.com/docs/git-fetch#_git_urls).

**Change/test:** Preserve repository-selecting URL components. Permit transport equivalences only through a narrowly specified, established mapping. Extend P05-TS06 with distinct SSH-user namespaces and distinct suffix-bearing paths sharing a branch SHA.

**B5 — INSIDE · Blocker: passing the validated URL value does not freeze Git’s routing**

**Location:** [§6.2 remote effects](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:472): “Every network command below addresses `<url>`.” Existing configuration is explicitly inside §9.0.

`git remote get-url` expands URL rewrites. Passing its output to another Git command applies URL interpretation again. [Git remote documentation](https://git-scm.com/docs/git-remote#Documentation/git-remote.txt-get-url), [Git URL handling implementation](https://github.com/git/git/blob/v2.54.0/remote.c#L740-L769).

**Scenario:**

1. Existing rewrites map URL U0 to U1, and U1 to U2.
2. Registration and `get-url` return U1. Brot validates U1.
3. Fetch and push receive U1 as a URL argument and resolve it to U2.
4. U2 has the leased branch SHA. Brot deletes a branch in the unchecked repository.

I confirmed the routing distinction using process-only `-c` configuration and commands that make no network connection: `get-url` returned `ssh://checked.example/o/repo.git`; resolving that returned value with `ls-remote --get-url` produced `ssh://wrong.example/o/repo.git`.

**Change/test:** Validate and constrain the endpoint actually used by both transport commands, including rewrite processing. Reject unsupported routing configurations rather than assuming a URL argument bypasses them. Add chained existing rewrites to P05-TS06. Remote-name repointing tests do not catch this.

**B6 — INSIDE · Blocker: same-path aliases remain writable while another object deletes their resource**

**Location:** [§9, step 6e exception 2](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:733); [step 10a](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:736); [§9.4 writer table](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:818). Step 10a claims the target object, while step 10d marks permitted same-path aliases cleaned.

**Scenario:**

1. Worktree object A and directory object B name the same directory.
2. Both pass step 6e. A becomes `cleaning`; B remains active.
3. Another brot process successfully pins B with `object validate B --keep`, or adds a blocker to B. The table permits these writes on active B.
4. A removes the directory and overwrites B’s status with `cleaned`.

This bypasses §2’s `keep` rule and FR-OBJ-7c. The overlapping-clean check does not reserve B against these other writers.

**Change/test:** Reserve the complete affected object group atomically, persist that group for recovery, and make every relevant writer consult the reservation. Extend P05-TS09/TS12 with pinning and blocker writes to an alias **after** the claim.

**B7 — INSIDE · Blocker: “original present, item absent” does not prove capture never happened**

**Location:** [§8.3 recovery row](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:616): “the capture never happened”; [§9.5 hard deletion](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:845). Hard mode removes the emptied `.purging` directory before step 10d.

**Scenario:**

1. Hard cleanup captures, verifies and deletes old file A.
2. Another tool recreates the original pathname with valuable file B.
3. Brot removes the empty `.purging` wrapper, then crashes before step 10d.
4. Doctor sees original present and item absent. It declares the capture never happened and releases to the old active status.
5. B now inherits an active, previously trusted record without a new registration. A later clean can delete B.

This defeats §2’s rule that completed objects revive only through registration—the same protection the revision added to normal purge completion.

**Change/test:** Retain durable evidence of destructive progress through database completion. Do not interpret pathname presence as operation identity. Add this exact hard-clean interleaving to P05-TS10, asserting final `cleaned` status and no automatic revival of B. The analogous worktree-completion case also needs coverage.

**B8 — INSIDE · Blocker: recovery binds availability to a mount pathname, not the recorded volume**

**Location:** [migration 3](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:318); [§8.3 evidence rule](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:598); [§9.5 purge](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:849). Evidence is available when the recorded “mount root is mounted.”

**Scenario:**

1. Volume A holds a quarantined item beneath `/Volumes/work`.
2. A is unmounted. A different volume B, containing a copied quarantine hierarchy, is mounted at that pathname.
3. The mount-root test passes. Containment and current traversal-device checks also pass.
4. Purge deletes B’s payload using A’s row. No rule compares the mounted volume or payload with A’s recorded identity.

Without a matching hierarchy, doctor can instead close A’s row as missing while A’s real item still exists offline.

**Change/test:** Record and verify volume identity, not just its mount location. Use recorded parent/item identity when interpreting recovery evidence. A different volume at the same pathname must remain unavailable until explicitly reconciled. Extend P05-TS05/TS10 with mountpoint reuse, not merely unmount/remount of the same volume.

**M1 — INSIDE · Major: targeted worktree repair still has a repository-wide footprint**

**Location:** [§6.2 effect 5](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:466); [C4](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:504): “No other ref, file or config key changes.”

**Scenario:** Another worktree has a stale or mismatched linking file. Brot repairs its captured target. Git subsequently traverses all worktrees and repairs the unrelated linking file too. This changes an unplanned resource and can make the target operation fail because of an unrelated worktree. [Git repair command](https://github.com/git/git/blob/v2.54.0/builtin/worktree.c#L1350-L1366), [repository-wide repair traversal](https://github.com/git/git/blob/v2.54.0/worktree.c#L599-L672).

**Change/test:** Specify a bounded linking-file repair operation, or explicitly redesign and synchronize the broader footprint. Add an unrelated broken worktree to P05-TS25; assert its metadata remains unchanged.

**M2 — INSIDE · Major: the fetch command still permits unplanned maintenance writes**

**Location:** [remote effect 1](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:474); C4’s enumerated Git footprint.

**Scenario:** Existing `fetch.writeCommitGraph=true` causes the fetch to write commit-graph files outside the listed footprint. Automatic maintenance is also enabled by default. [Git fetch options](https://git-scm.com/docs/git-fetch#Documentation/git-fetch.txt---no-auto-maintenance), [Git configuration](https://git-scm.com/docs/git-config#Documentation/git-config.txt-fetchwriteCommitGraph).

**Change/test:** Add `--no-auto-maintenance` and `--no-write-commit-graph`, and test existing maintenance configuration in P05-TS06/TS01.

**I1 — INSIDE · Minor: contradictory contract and acceptance-test text remains**

**Location:** [C4](/Users/stevemorin/c/bitrot-sanitation-s9fix/docs/design.md:504) and [P05 tests/tasks](/Users/stevemorin/c/bitrot-sanitation-s9fix/PROJECTS.md:245).

| Remaining contradiction | Concrete consequence | Correction |
|---|---|---|
| C4 permits moves only from original roots to item paths. | Required move-back and `<n>` → `<n>.purging` moves violate the literal contract. | Enumerate all permitted directed moves. |
| TS05 initially omits `<machine_id>`; its addition requires the namespace. | Two incompatible expected paths. | Replace the old expectation. |
| TS06 still says deletion addresses the remote “by its name.” | It contradicts the revised URL-value requirement. | Remove the old sentence. |
| TS10 initially promotes “after the capture rename” to `held`; its addition protects unverified captures. | The old assertion can reintroduce automatic purge of an unverified item. | Distinguish rename from verification commit everywhere. |
| TS13 initially expects failed move-back to produce `held`/`quarantined`; its addition requires `pending`/`cleaning`. | Opposite recovery invariants. | Replace the old assertion. |
| TS17 substitutes a symbolic ref after 10b but expects stage 4 or 10b to detect it. | The stipulated check has already finished. | Assert the transaction’s non-dereferencing behavior at that boundary. |
| T06 still places locks under `<data>`; the design uses `<db-dir>`. | Implementation can recreate the two-lock-location problem. | Update the task path. |
| The deliverable removes the original worktree directly. | The example omits capture, verification and repair. | Replace it with the revised effect sequence. |

The appended “Round 2” clauses do not remove the older contradictory requirements.

**State-termination audit**

The ordinary table branches have named exits, but the “only three states need a person” claim is not established.

| State or interruption | Specified ending command | Assessment |
|---|---|---|
| `active` / `blocked` / `ready` | `object clean`; `blocker resolve` or evaluation; `object validate` as applicable | Named paths exist. |
| `keep` | `object update --status active` | Explicit unpin exists. |
| Claim committed, nothing captured | `doctor --fix` releases and abandons the pending row | Fresh-area case is fixed. |
| Unverified capture, original free | `doctor --fix` or `object restore` moves back | Protects against purge; worktree repair boundaries remain B2. |
| Unverified capture, original occupied | Free original then restore/fix, or `--assume-lost` | Named escape exists; no automatic deletion. |
| Verified quarantine capture | Doctor finishes `held`/`quarantined`; restore or purge ends it | Volume identification remains B8. |
| Verified worktree capture, before/after repair | Doctor moves back and repairs | Incomplete under partial removal, interrupted repair or prune: B2. |
| Hard `.purging` remainder | Doctor/purge retries; `--assume-lost` abandons an undeletable remainder | Named exits exist. |
| Destruction completed before final commit | Doctor finishes | Recreated original is misclassified: B7. |
| Local branch claim | Doctor finishes or releases using atomic ref evidence | Specified for both transaction outcomes. |
| Remote branch claim | Doctor finishes with backup/no tracking ref; otherwise releases and next clean fetches | Named exits exist; endpoint flaws remain B4/B5. |
| Trash, PR, custom or stale-worktree-entry claim | Doctor finishes or releases as specified | Named paths exist. |
| Interrupted restore or purge with `held` row | Doctor’s held-row rules | Wrapper retention through commit must remain explicit. |
| `abandoned` / `restored` / `purged` rows | Already closed; doctor removes empty wrappers | Nonempty remnants require the documented manual handling. |
| `cleaned` / `gone` objects | Registration revives; a stale worktree entry has its special clean | Named paths exist. |
| Missing claim/quarantine rows | Doctor’s missing-row table | All three stated combinations now have rules. |

B2 creates additional manual recovery work through an ordinary operation failure or kill, without an outside database edit. `--assume-lost` can discard bookkeeping while a claim remains; it cannot reconstruct missing worktree administration or deleted private refs.

**(2) OUTSIDE-the-model observations**

- **OUTSIDE:** Deliberately replacing a branch with a same-SHA symbolic ref after the final check. The specified `option no-deref` is the appropriate one-option hardening and protects the referent.
- **OUTSIDE:** Deliberately inserting a bind mount between a directory’s mount check and its open. On Linux, `openat2` with `RESOLVE_NO_XDEV` provides one-flag hardening against mount crossings, including bind mounts. The design currently specifies separate mount checks and `openat`. [Linux API documentation](https://man7.org/linux/man-pages/man2/openat2.2.html). An ordinary container mount operation must still be classified INSIDE.
- **OUTSIDE:** A hostile same-user process editing the database, config or backup refs. No single flag establishes a security boundary against that actor.

These observations add no open blockers.

**(3) Threat-model judgment**

Excluding a hostile local user and programs deliberately synchronized to defeat checks is defensible for this CLI. Excluding ordinary writers, commits, maintenance, mount changes or worktree pruning would not be defensible for unattended agent use. The current text correctly labels several such situations INSIDE, but then accepts data loss as a residual. That does not meet the gate requested here. In particular, an agent already working in a directory does not become a deliberate racer merely because its next commit occurs after brot’s final check.

**(4) Round-2 findings NOT fully resolved**

The assessments below concern the written design and proposed tests, not executed P05 tests.

| Round-2 finding | Remaining issue | Would the named test catch it? |
|---|---|---|
| Codex B3: worktree files/HEAD binding | B1 and B2 | TS11 tests changes before captured verification. TS25 tests refusal before deletion. Neither requires the remaining boundaries. |
| Codex B6: endpoint pinning | B5 | TS06 tests remote-name changes, not reinterpretation of the captured URL through existing rewrites. |
| Codex C1: complete footprint | M1, M2 and I1 | Literal TS01 enforcement should expose some violations, but its contract and fixtures still need correction. |
| Claude B2: private worktree state | B3 | TS11 catches the paused rebase/autostash fixture, not independent private refs. |
| Claude M5: same-path objects | B6 is a regression introduced by the exception | TS12 checks protection before claim, not subsequent alias writes. |
| Claude M7: revival requires registration | Normal purge is fixed; recovery still permits B7 | TS05 checks normal completion. TS10 lacks the recreated-original completion boundary. |
| Claude M10: URL comparison | Availability improved, but normalization introduces B4 | TS06’s GitHub equivalence case cannot establish equivalence on arbitrary servers. |
| Claude m12: post-check limits | Loss is documented rather than prevented | TS27 expressly accepts selected inside-model losses. |

The remaining mapped round-2 findings are resolved at the **text/specification level**, subject to the new findings above: Codex B1/B2/B4/B5/B7–B11, M1–M3 and C2–C3; Claude B1/B3/B4, M1–M4/M6/M8–M9/M11–M12, m1–m11 and m13–m15. Relevant safeguards now have named fixtures, including exclusive attempt directories, verification markers, inherited locks, mount checks, full-ref pushes, explicit tracking-ref deletion and missing-row recovery.

Mechanical consistency checks found:

- Every referenced numbered step exists.
- Every used `BROT` code appears in §14.
- No catalogued code was removed or renumbered, and no exit assignment changed from `43a8531`.
- Status and schema identifiers match the declared model.
- All 46 declared P05 task/test IDs are unique.

Q-A’s no-copy choice and Q-C’s named-key overrides have no additional independent blocker. Q-B remains affected by B1/B3. Q-D remains affected by the distinction explained above.

**(5) What could not be assessed**

No section-9 implementation exists. Filesystem, Git and recovery traces were therefore assessed from the design and upstream sources. Read-only scope prevented destructive reproduction. Linux mounts, exclusive rename on different filesystems, actual child-lock inheritance, Trash behavior, filesystem power-loss ordering and real GitHub failures were not exercised. P03 import/prune behavior—especially imported quarantine rows and duplicated registry identity—also remains insufficiently specified to establish its interaction with this pipeline.

**Model:** GPT-6, Codex. The exact serving variant is not exposed.

Open blockers (inside the threat model): 8

Codex session ID: 01a1d972-3d1a-7d43-a663-6922cee88724
Resume in Codex: codex resume 01a1d972-3d1a-7d43-a663-6922cee88724
