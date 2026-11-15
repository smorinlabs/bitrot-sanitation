Item 1 (copy stage): NOT CONFIRMED
Item 2 (repository completeness): NOT CONFIRMED

Confirmed detached HEAD `da7c3fcd6ccbab29f85d88f8830eecf12a477c11`. Checked only the two items, their revised text and corresponding P05 tests, plus the copy blocker identified separately below. Experiments establish the specified primitives and comparisons, not an implemented brot pipeline.

## Item 1 — The clock fix closes the earlier sequence; mapped writes still block shipping

The lagging-server-clock sequence now stops at the first operation of T1, or R2 for restore: the opened source directory's filesystem type is not `apfs`, so copying refuses and the item stays held. The destination check is also bound to an opened directory and the mount of the eventual staging directory. A path spelling cannot make an unsupported destination pass.

The original single-file descriptor-write sequence still stops at T4's post-read comparison. On a listed filesystem, a plain same-size write changes ctime or mtime; the three snapshots must match. The freshness margin and the 0.5-second clock tolerance are consistent: the 3-second age requirement exceeds the assumed maximum 2-second tick by 1 second. Comparing against the largest observed real-time-minus-monotonic difference catches a sampled backward step, including one following a sampled forward step. This does not prove that no clock excursion occurred between readings; the text states that limitation.

An unchanged tree can finish. Reading does not reset its mtime or ctime. The bounded wait can refuse a busy or future-dated item safely without leaving an endless operation. Linux types remain candidates, so the current text correctly leaves Linux cross-volume items beside their originals.

**Remaining blocker: memory-mapped writes, inside the threat model, cross-volume copy.** This is an ordinary write before the final comparison, and the owner has not accepted its loss. Therefore the copy stage cannot be confirmed by the round-4 definition.

**Sequence**

1. An application maps an APFS file for shared, writable access before capture. It writes and flushes a page, then keeps the mapping open. Capture can move the file without invalidating that mapping.
2. The file becomes more than 3 seconds old. T1 records the snapshot and hashes its current content. T4's pre-read snapshot matches, and T4 copies the same content.
3. Before T4's post-read comparison, the application changes the already writable page through the mapping. It changes bytes without changing size. In the reproduced APFS case, neither mtime nor ctime advances.
4. T4's post-read snapshot, T7 and T10 all match the original snapshot. T6 verifies the destination against the old-content manifest. The filesystem allow-list and clock checks pass too: this is APFS, with no clock adjustment.
5. T10 unlinks the source. The application eventually closes its mapping and descriptor. Only the older destination content survives.

**Text allowing it**

§9.6 explicitly says:

> During a transfer or a cross-volume restore, a program that changes a file through a memory mapping may not move the file's times before brot's last comparison of that file. The copy stage cannot see such a write, and it is lost with the source. It lands before the last comparison, so the owner's accepted loss above does not cover it; it is a residual.

That is a concrete inside-model data-loss sequence. Calling it a residual does not change the blocker definition. The accepted loss concerns a write between the last comparison and deletion; this write precedes those comparisons.

**Reproduced:** Python's writable shared `mmap` in `.review-scratch/confirm2/mapped-source`. `df -T apfs .review-scratch` confirmed the experiment's volume matches the allowed type. After an initial mapped write and flush, I waited over 3 seconds, copied the old bytes, changed the mapping, and compared the recorded fields. Results:

```text
fresh: true
T4_before_equals_T1: true
T4_after_equals_T1: true
T7_equals_T1: true
T10_equals_T1: true
copy_hash_matches: true
source_content: NEW CONTENT\n
copy_content: old content\n
```

The recorded and post-write mtime/ctime values were identical. After unlinking the source and closing the mapping and descriptor, the retained copy still contained `old content\n`. No artificial timestamp restoration or clock manipulation was used in this experiment.

**Smallest closing change:** apply the owner's automatic ending: remove the transfer and cross-volume restore from P05. Keep cross-volume items held in the beside-item area, with same-volume rename restore and the existing purge path. A copy implementation would instead need a source-stability mechanism that covers existing writable mappings; adding another metadata comparison does not close this sequence.

Lesser points:

- The unsupported-source and unsupported-destination refusals close the previously reported clock-precondition gap; the refusal and mount-binding tests are present in P05-TS28/TS29.
- A plain descriptor write on an aged, single-link APFS file is detected; the descriptor counterexample involving preserved timestamps and hard links appears under the separate heading below.
- The unsampled backward-and-forward clock excursion remains expressly documented. It is not needed for either reproduced copy loss in this report.

## Item 2 — The filtered clone is caught; filesystem-level object-store sharing is missed

The earlier filtered-clone sequence now stops at the direct object walk. With the configuration removed, the walk exits 128 for the missing blob. With configuration intact, the early configuration refusal applies; independently, the final walk also exits 128. A present tracking ref permits refusal during the stage-4 check; without one, the execution check runs after the pinned fetch and before a backup ref or deletion. The already-absent remote case also has that ordering.

**Reproduced:** re-ran `.review-scratch/confirm/filter-clone-kept-ref` with every name returned by the installed Git's `rev-parse --local-env-vars` removed, then set `GIT_NO_LAZY_FETCH=1` and `GIT_NO_REPLACE_OBJECTS=1`. Ran the exact final command:

```text
git -c core.commitGraph=false rev-list --objects --missing=error <topic-sha>
```

Both configuration states returned:

```text
exit: 128
fatal: missing blob object '1523f2885e163cc42476113a185b33b5c5153793'
```

**Remaining blocker: a symlinked shared object store, inside the threat model, branch and remote branch.** This defeats the claimed implication from successful lookup to independent retention without corrupting any object.

**Sequence**

1. Two repositories have separate refs and configuration. Repository B's `objects/` directory is a fixed filesystem symlink to repository A's `objects/` directory. This is an existing storage arrangement, not a link swapped during cleanup.
2. A has a `topic` commit with unique content. B has a direct tracking ref to that commit and a remote pointing to A. Neither repository is shallow. There are no Git alternates, grafts or partial-clone settings.
3. The pinned fetch succeeds. In the prescribed sanitized environment, the direct walk exits 0 because the symlink makes every object readable. All three other tests pass.
4. Brot writes its backup ref into B's separate refs directory and successfully deletes A's topic branch with the specified lease.
5. A expires its reflogs and garbage-collects. Its garbage collector does not consult B's refs, so it removes topic's unique objects from the shared directory.
6. B's backup ref still exists, but its commit and unique blob are gone. Brot cannot restore the history it deleted.

**Text allowing it**

§6.2, “Why these four establish the property,” asserts:

> With no alternates, every object git can find is in this repository's own object store.

The borrowing test checks only:

> `objects/info/alternates` in the common git directory lists an object store, or `GIT_ALTERNATE_OBJECT_DIRECTORIES` is set for the call.

Neither tests filesystem symlinks. A lookup through a symlink does not establish that the garbage collector governing the target store sees this repository's backup refs. The stated assumption that objects are undamaged does not excuse this case: they are complete and undamaged when checked, then ordinary donor garbage collection removes them.

**Reproduced:** Apple Git 2.54.0, `.review-scratch/confirm2/symlink-donor.git` and `symlink-borrow.git`, with the final sanitized environment and command. No symlink changed after setup. Results before deletion:

```text
walk_exit: 0
shallow: false
alternates_exists: false
alternate_env_set: false
grafts_exists: false
partial_config: ''
```

The exact pinned fetch and full-ref leased push succeeded. After donor reflog expiration and garbage collection:

```text
leased_push_exit: 0
backup_ref: 4036334aadd250ff0193ef9942f0ac718925e0ff
backup_commit_exit_after_donor_gc: 1
blob_exit_after_donor_gc: 1
```

The final two checks used `git cat-file -e`; exit 1 means the object is absent. This is the original independent-retention problem through a filesystem sharing mechanism rather than Git's alternates mechanism.

**Smallest closing change:** refuse symlinked object-store directories and symlinked object entries, including pack files and object fan-out directories, before relying on the direct walk. Check with non-following filesystem operations and add this fixed-symlink fixture to P05-TS06. The text must distinguish “Git can currently read the object” from “this repository's refs independently retain it.”

Lesser points:

- Disabling replace objects and commit-graph lookup, refusing grafts and shallow history, and removing Git's repository-local environment variables address the traversal shortcuts identified in the fix's argument.
- The 120-second limit fails closed. It can reject a complete repository whose walk is too slow; that is a stated availability limit, not data loss.

## Additional copy-stage blocker encountered while checking Item 1

**Blocker, inside the threat model, cross-volume copy:** a timestamp-preserving descriptor writer can evade T10's reduced comparison for a later hard-link name, on APFS with no clock adjustment.

**Sequence**

1. A file has two names, `a` and `b`, inside the item. An ordinary application retains a writable descriptor. T1, T4 and T7 pass after the freshness wait; the verified destination contains the old content.
2. T10 compares and unlinks `a`. This changes the inode's ctime and link count.
3. Before T10 compares `b`, the application writes different bytes of the same length through its descriptor and restores the saved mtime, as a timestamp-preserving updater can do. Ctime changes, but mtime returns to its saved value.
4. T10's comparison of `b` passes: device, inode, type, size and mtime match, and the link count is the original count minus one. Its changed ctime is deliberately ignored.
5. T10 unlinks `b`. Closing the descriptor loses the newer content; only the old verified copy survives. The write preceded `b`'s final comparison, so the owner's accepted loss does not cover it.

**Text allowing it:** §9.5, “Source stability,” compares a later name of a hard-link group using:

> device, inode, type, size, mtime. The link count must be the recorded one less the names T10 has already unlinked

The accompanying explanation omits ctime because brot's earlier unlink changed it. The claim that a content change must then be seen through size or mtime is insufficient for timestamp-preserving writers.

**Reproduced:** `.review-scratch/confirm2/hardlink-fd/`, using `os.pwrite` through a pre-existing descriptor and `os.utime` on that descriptor to preserve mtime. All T4, T7 and first-name T10 comparisons passed; the later-name T10 comparison passed too, while ctime differed and the source contained `NEW CONTENT\n`. The verified copy contained `old content\n`. Both source names were then unlinked and the descriptor closed.

**Smallest closing change:** the owner's removal of the copy stage closes this too. If the stage is retained later, conservatively refuse files with multiple hard links until its deletion protocol can detect timestamp-preserving writes despite brot's own ctime changes.

Conduct: all repository inspection was read-only; experiments and this report were written only inside `.review-scratch/`; no network, brot build, `git add`, `git commit` or `git stash` was used, and no tracked file was changed.
