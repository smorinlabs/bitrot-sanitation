Confirmation: NOT ALL CLOSED

| Finding | Verdict | One sentence |
|---|---|---|
| B1 | closed with a new problem in the fix | The original write is caught by T4, but the new freshness guard allows the same loss when the source timestamps use a sufficiently lagging server clock. |
| B2 | closed with a new problem in the fix | The original alternates case is refused, including environment alternates and linked worktrees, but the new completeness predicate misses a filtered clone whose promisor configuration was removed. |

Confirmed HEAD: `ef951a2ea0bacc21a5c746c0745a0135130815e2`. Scope: the two findings, their fixes, and the corresponding P05 tests. These are design confirmations; no brot implementation exists to test.

## B1 — Original sequence stopped; clock precondition remains unenforced

The original scenario now stops at T4's post-read snapshot: its mtime or ctime differs from T1 and T4's pre-read snapshot, so the transfer abandons without deleting the source. T7 and T10 use that validated baseline instead of accepting the post-write metadata as a new baseline. R3 explicitly requires before/after snapshots too, closing the same original restore sequence. P05-TS28 and P05-TS29 include the required descriptor-write case.

I repeated the descriptor experiment in `.review-scratch/confirm/aged-source`, after waiting until both timestamps were at least 3 seconds old. Results:

```text
freshness_precondition_passes: true
T1_equals_T4_before: true
T4_after_equals_T1: false
abandon_preserves_new_source: true
```

The timestamp-tick argument is valid under its stated assumptions: a common clock that does not move backward, and timestamp rounding down by at most 2 seconds. Once a recorded timestamp is at least 3 seconds old, a subsequent write cannot receive that timestamp. An unchanged tree can complete: inspection does not reset the source's mtime or ctime, and waiting once ages the entries. The 15-second total wait bounds refusal for busy or future-dated entries. Those refusals preserve the held item; they do not create an endless operation or an unendable row. The author's claim that every transfer waits about 3 seconds assumes the same source/client clock relationship.

**New problem in the fix: blocker, cross-volume copy, inside the threat model.** The design documents failures of the clock assumption but does not prohibit destructive copying when that assumption fails.

**Sequence**

1. The source filesystem uses a server clock 60 seconds behind the client, with timestamps rounded down to 2-second ticks. An ordinary application already has the source open. No clock changes or deliberate racing are necessary.
2. A same-size source file is written at client time 100.1 seconds. Its mtime and ctime are both 40 seconds according to the server clock.
3. T1 runs at client time 100.2 seconds. Both timestamps appear 60.2 seconds old, so the freshness guard passes immediately. T1 snapshots the metadata and hashes the old content.
4. T4's pre-read snapshot matches. It reads and hashes the old bytes.
5. At client time 100.5 seconds, the application overwrites the file through its existing descriptor with different content of the same length. The server is still in the same timestamp tick: mtime and ctime remain 40 seconds. Device, inode, type, size and link count are unchanged too.
6. T4's post-read comparison, T6's destination hash check, T7 and T10 all pass. T10 unlinks the source before the tick changes.
7. After the application's descriptor closes, only the old destination content survives. This is the original B1 loss before the final comparisons, rather than the previously documented write-after-T10 window.

**Text permitting it**

§9.5, “Fresh entries”:

> So before brot takes the first snapshot of an entry, the entry's mtime and ctime must both be at least 3 seconds older than the current time.

The same paragraph explicitly acknowledges:

> It does not hold on a network filesystem that stamps with a server's clock, or after the clock is set back; §9.6 lists both.

§9.6 classifies the resulting missed write as “In scope, residual.” Listing a loss does not enforce the new guard's precondition or make that loss owner-accepted. The confirmed owner decisions do not exclude ordinary network filesystems or accept this content loss.

**Verification status:** inferred filesystem scenario, with the timestamp arithmetic reproduced in a deterministic Python model, not on a mounted network filesystem. With 2-second ticks and the common clock, the model gave old stamp 100 seconds and post-write stamp 104 seconds after the wait. With the lagging server clock, it gave stamp 40 seconds before and after the write while the freshness test passed. Thus the failure does not require timestamps coarser than the advertised 2-second bound. The real descriptor experiment above confirms the original fix under a local clock.

**Smallest text change:** make the timestamp/clock assumptions an enforced prerequisite for destructive transfer and cross-volume restore. Refuse sources whose timestamp clock or resolution cannot meet the guard, including server-stamped network sources without a proven clock bound. Specify refusal on a clock rollback that invalidates the age bound. Add the skewed-clock case to P05-TS28/TS29 and require preservation of the source. Do not merely list those failures as residual losses.

## B2 — Alternates stopped; configuration alone does not establish completeness

The original `git clone --shared` scenario now stops in the non-overridable `partial-clone` check, before fetch or deletion. `GIT_ALTERNATE_OBJECT_DIRECTORIES`, the environment variable naming additional object stores, is explicitly preserved for inspection and causes refusal when set. A linked worktree uses its repository's common Git directory, so the common-directory `objects/info/alternates` check covers it too. I created a linked worktree of the earlier borrowing fixture and confirmed that `git rev-parse --path-format=absolute --git-common-dir` resolves to the borrowing repository's `.git`, where the alternates file exists.

The shallow-repository check also closes a genuine incomplete-history case. Blanket refusal is conservative: a repository can already contain every needed object despite retaining an alternates entry or partial-clone configuration. That may reject a safe individual cleanup, but it follows the chosen policy of refusing instead of proving or materializing independent completeness. I do not count that conservatism as a defect.

**New problem in the fix: blocker, branch and remote branch, inside the threat model.** Ordinary remote reconfiguration can remove both configuration indicators of a filtered clone while its object store still lacks blobs.

**Sequence**

1. A local donor repository has a `topic` commit containing a unique blob, meaning one file-content object.
2. Clone it with `--filter=blob:none --no-checkout`. Keep `topic` as a local branch so it remains available for fetch negotiation without materializing its blobs.
3. Run ordinary `git remote remove origin`, then `git remote add origin <same-url>`. This removes `remote.origin.promisor` and its filter configuration. In the reproduced clone, `extensions.partialclone` is also absent. The filtered pack and its `.promisor` marker remain.
4. Refresh the tracking ref with the specified pinned fetch, then register the remote branch after this reconfiguration. That fetch leaves the blob missing. The new predicate passes: no partial-clone configuration, no shallow boundary, no alternates file or alternate-object environment variable.
5. Execute the specified pinned fetch. Git negotiates using the existing topic commit and does not fetch its missing blob.
6. Create the backup ref and execute the specified leased push deletion. Both succeed.
7. The donor expires reflogs and garbage-collects. The unique blob disappears from the donor. It was never present in the clone, so the backup ref cannot restore the deleted branch's file content.

**Text permitting it**

§6.2, “Partial clones and other repositories that do not hold their own complete history,” defines the partial-clone test as:

> `extensions.partialclone` is set, or any remote has `remote.<name>.promisor = true`.

Its other two tests inspect shallow state and alternates. None detects surviving promisor packs after the remote configuration is removed. The high-level requirement to hold complete history is therefore not established by the prescribed predicate.

**Verification status:** reproduced on Apple Git 2.54.0 in `.review-scratch/confirm/filter-donor.git` and `filter-clone-kept-ref`. The clone and push used `file://` transport entirely inside scratch; no network was used. The experiment used a local topic branch before removing and re-adding the remote, then the exact §6.2 pinned-fetch flags and full-ref leased push. I also repeated the fetch with the tracking ref already present, to cover registration before the execution fetch; the blob remained missing after both fetches. Captured results:

```text
partial settings: ''
blob before fetch exit: 1
blob after pinned fetch exit: 1
donor blob after gc exit: 1
clone blob after gc exit: 1
backup commit exists exit: 0
```

“Partial settings” is the output of `git config --get-regexp 'promisor|partialclone'`. The object checks used `git cat-file -e`: exit 1 means the object is absent. The leased push succeeded. The clone was not shallow and had no alternates. This is an additional ordinary incomplete-object state missed by the three operational tests, rather than a deliberately corrupted object store.

**Smallest text change:** extend the non-overridable predicate to reject surviving promisor-pack markers in the effective common object store, regardless of current remote configuration. Add a P05-TS06 fixture that preserves a local topic branch, removes and re-adds the promisor remote, and proves refusal before deletion. This closes the reproduced configuration-removal case while retaining the design's refusal strategy.

Conduct: read only the reviewed repository's documents, diff and Git state; wrote only inside `.review-scratch/`, including this `CONFIRM.md`; experiments used throwaway files and repositories there, with no network, brot build, `git add`, `git commit` or `git stash`; no tracked file changed, and Git confirmed no staged or tracked diff.
