Gate: BLOCKED
Blockers inside the threat model: 2. Majors: 0. Minors: 0.

Reviewed detached HEAD `915b66ca0c6d47a1a9eae98f248303cc1ce02f55`, confirmed with `git rev-parse HEAD`. These are design findings, not findings against an implemented brot binary. Both underlying failure mechanisms were reproduced locally.

| ID | Severity | Component | Inside or outside | Section | One-sentence finding |
|---|---|---|---|---|---|
| B1 | blocker | cross-volume copy | inside | §9.5 T4, T7, T10; R3, R4, R7 | Recording source metadata only after reading its bytes allows an ordinary write to pass every later stability check while the older copy replaces the newer source. |
| B2 | blocker | branch and remote branch | inside | §6.2 Partial clones and remote-branch effects; §9.6 | A repository borrowing objects through Git alternates passes the checks, but its backup ref does not retain those objects when the donor garbage-collects the deleted remote branch. |

## B1 — The source-stability baseline can describe bytes that were never copied

**Scenario**

1. An ordinary application has the source file open before capture. Capture moves the file into the beside-item quarantine area, leaving that descriptor usable.
2. T1 hashes the file's old content into the manifest.
3. T4 reads those same old bytes into the destination and computes the expected hash.
4. Before T4 records the source descriptor's metadata, the application writes new content through its existing descriptor. The write completes and changes mtime and ctime.
5. T4 records the new metadata. There is no required comparison with metadata from before the read.
6. T6 verifies the destination against the old-content manifest. T7 compares the source with T4's new metadata. Both pass.
7. T9 commits. T10 compares the source with the same new metadata, passes, and unlinks it.
8. The application closes its descriptor. Only the old destination bytes survive. The newer data was lost during a quarantine clean, without an override or an owner-accepted loss.

The application need not know brot exists. The experiment forces this scheduling order to make an ordinary concurrent write reproducible. The write occurs before T7 and T10, not in the documented residual window after T10's last comparison. The same gap applies to cross-volume restore through R3, R4 and R7.

**Text allowing the sequence**

§9.5, Copy (T4):

> When brot finishes reading a source entry it records that entry's `(st_dev, st_ino, type, size, mtime, ctime, link count)` from the open descriptor; T7 and T10 compare against these values.

§9.5, T7:

> every entry, and the set of names, must equal what brot recorded when it read the entry in T4

§9.5, T10:

> Immediately before each `unlinkat`, `fstatat` the entry and compare it with the values recorded in T4

Recording only after the read lets the check baseline advance past a write that the copied bytes do not contain. Hash verification proves the destination matches T1; it does not prove the current source still matches it.

**Reproduction**

Reproduced the relevant content and metadata predicates with `python3` in `.review-scratch/t4-read-stat/`. No cross-volume mount is needed to demonstrate this ordering defect. The experiment used a pre-opened writable descriptor and performed these operations in order:

```python
manifest = sha256(source.read_bytes())
with source.open('rb') as reader:
    copied = reader.read()
    destination.write_bytes(copied)
    os.pwrite(writer, b'NEW CONTENT\n', 0)
    os.fsync(writer)
    recorded = fields(os.fstat(reader.fileno()))
# fields: device, inode, mode, size, mtime_ns, ctime_ns, link count
# Compare destination hash to manifest; compare source stat to recorded twice.
source.unlink()
os.close(writer)
```

The initial bytes were `old content\n`. Captured output:

```text
{"T4_hash_matches_T1": true, "T6_destination_matches": true, "T7_matches_T4_record": true, "T10_matches_T4_record": true, "source_before_unlink": "NEW CONTENT\n", "destination": "old content\n"}
After T10: source absent; surviving destination = 'old content\n'
```

This reproduces the filesystem mechanism and the specified comparisons; it is not a complete implementation of the transfer.

**Smallest text change**

Require T4 to record source metadata before reading content and again afterward, and abandon unless both snapshots match in every stability field. Use that validated snapshot for T7 and T10. Apply the same rule to R3. Preserve the existing rule that a mismatch keeps the source authoritative.

Add a deterministic P05-TS28/P05-TS29 case that writes through an existing descriptor after the final content read but before the post-read `fstat`. P05-TS28 currently expects a write during copying to cause a hash mismatch; this ordering produces no hash mismatch and must instead fail the metadata comparison.

## B2 — Backup refs do not retain borrowed Git objects

**Scenario**

1. Repository A has `main` and a `topic` branch with unique committed file content.
2. Repository B is an ordinary `git clone --shared` of A. B's `objects/info/alternates` points to A's object store. B is not a partial clone and has no promisor remote.
3. Register A's remote branch `topic` in B. Its tracking ref is direct, the effective URLs match registration, and all specified checks pass.
4. Execute the exact pinned fetch from §6.2. The needed objects are already accessible through the alternate, so Git does not create an independent local copy in B.
5. Brot creates `refs/brot/backup/9/1` in B and successfully executes the specified leased deletion against A.
6. A subsequently expires its reflogs and runs ordinary garbage collection. A does not consult backup refs in B, so it removes topic's unique objects.
7. B's backup ref still contains the commit ID, but the commit and its content no longer exist in either object store. The deleted branch cannot be restored from brot's backup.

This uses existing Git configuration and ordinary maintenance. No URL changes, deliberate racing, hostile user, partial clone, or deletion of B's repository or backup ref is involved. The worktree backup guarantee has the same dependency when a worktree's objects are borrowed, but the reproduced remote-delete sequence alone establishes this finding.

**Text allowing the sequence**

§6.2, Partial clones:

> A repository with `extensions.partialclone` set, or any remote with `remote.<name>.promisor = true`, refuses remote-branch and worktree cleanup.

That refusal does not cover alternates. The remote-branch effects require the pinned fetch followed by a backup ref and the leased push; they do not require independent ownership of the fetched object closure, meaning the commit and every tree, blob and ancestor needed to restore it.

§9.6 promises:

> Every commit that a deleted branch, a removed worktree's HEAD or one of its private refs pointed at when brot checked stays reachable under an immutable `refs/brot/backup/…` ref; partial clones, where that would not hold, refuse.

A ref in the borrowing repository does not protect objects from the donor's garbage collection. This also violates FR-DEL-7's retained-history requirement.

**Reproduction**

Reproduced with local Git repositories under `.review-scratch/alternates/`, with user/system Git configuration disabled for the experiment. No network transport was used.

After creating A's unique topic commit and cloning B with `git clone --shared`, ran the §6.2 fetch and push forms:

```text
git -c fetch.prune=false -c fetch.pruneTags=false fetch --refmap= --no-tags --no-recurse-submodules --no-auto-maintenance --no-write-commit-graph --no-write-fetch-head origin +refs/heads/topic:refs/remotes/origin/topic
git update-ref refs/brot/backup/9/1 <topic-sha>
git push --force-with-lease=refs/heads/topic:<topic-sha> origin :refs/heads/topic
```

Here `<topic-sha>` was the actual newly created commit ID. Then ran `git reflog expire --expire=now --all` and `git gc --prune=now` in A. Captured output:

```text
planned leased deletion exit: 0
backup resolves before donor gc: 0
backup ref still recorded: f6af0fbb61201193b767e7c79e5f43d559bf1f01
backup object resolves after donor gc: 1
local partial clone config: ''
```

The resolution checks were `git cat-file -e <topic-sha>`; the numbers are exit codes. The backup name was read with `git rev-parse refs/brot/backup/9/1`. A separate experiment also reproduced loss of a borrowed worktree HEAD despite a backup ref after worktree removal and donor garbage collection.

**Smallest text change**

Add a non-overridable refusal for borrowed object stores before any Git deletion that relies on backup refs. Check both `objects/info/alternates` and `GIT_ALTERNATE_OBJECT_DIRECTORIES`, including their effective use by the repository. Refusing these repositories is a smaller change than specifying object materialization and independent retention.

Add shared/reference-clone fixtures to P05-TS06 and P05-TS11. Assert refusal before deletion, or, if materialization is chosen, prove restoration after the donor removes its objects. The existing partial-clone fixtures do not cover this case.

## Earlier findings checked

The following are checks against the revised text unless an experiment is identified above; they are not claims that an implementation passed tests.

- Round 1 Codex #2, restore overwrite: resolved in text by exclusive rename with no plain-rename fallback.
- Round 1 Codex #3, copy/source stability: not fully resolved; B1 passes the newly specified T7 and T10 checks.
- Round 1 Codex #4, durable verification evidence: manifest, flush and phase-marker provisions now address the stated missing-evidence mechanism; B1 is a separate source-baseline failure.
- Round 1 Codex #5, protected children: the descendant checks and atomic claim reservations address the original omission.
- Round 1 Codex #6 and #7, live recovery and restore/purge exclusion: the common object lock addresses the original omission.
- Round 1 Codex #8, local branch movement: the old-SHA delete and backup creation now share a ref transaction.
- Round 1 Codex #12, overwritten backups: per-attempt, create-only refs address the original overwrite.
- Round 1 Codex #13, lost `keep`: existence reconciliation now preserves intent.
- Round 2 Codex B2, cross-registry quarantine collisions: registry namespaces, exclusive attempts and payload-only deletion address the original shared-wrapper deletion.
- Round 2 Codex B4, retained objects: the partial-clone case is refused, but the broader independent-retention requirement remains incomplete for alternates; reproduced as B2.
- Round 2 Codex B9 and B11, unverified capture and never-created area: `verified_at` gates promotion, and a claim without `capture_started_at` releases without area evidence.
- Round 2 Codex B10, orphaned worktree child: recovery no longer releases a started removal while Git still lists the worktree; `--assume-lost` provides an explicit ending.
- Round 3 Codex B3, private refs: the backup transaction now includes enumerated private refs; independent object retention still needs B2's guard.
- Round 3 Codex B6, writable aliases: every claim-group member now becomes `cleaning` atomically.
- Round 3 Codex B7 and B8, recovery phase and area identity: phase markers, area IDs and attempt tokens address the reported inference and wrong-volume mechanisms.
- Round 3 second reviewer B1 and B2, revived child and repository-contained objects: the three exception conditions and repository matching are present and rechecked at claim.
- Round 3 second reviewer B3, stale worktree path: absence is explicitly required again before removal.
- Round 3 second reviewer B6, restore beneath a cleaning root: reciprocal restore/claim reservations address the reported overlap.

The P05 test list was checked against the pipelines. Its copy-write and partial-clone tests need the additional cases above. No owner decision is counted as a finding. Because B1 is in cross-volume copy, the brief's gate rule sends this result back to the owner rather than narrowing P05 solely to files and folders.

Conduct: read-only Git and document inspection ran in the review worktree; Python filesystem experiments and throwaway Git repositories ran only in `.review-scratch/`; no network or brot build was used; no staging, commit, stash, or tracked-file change occurred in the reviewed repository, and nothing outside the scratch directory was written. Commits and branch operations were confined to the throwaway experiment repositories. The requested Rex session rename was attempted but denied by the sandbox before connecting.
