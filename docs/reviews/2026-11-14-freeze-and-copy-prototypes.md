# Prototypes: worktree freeze edge cases (E1 to E4) and cross-volume copy (E5)

Saved by the coordinator on 2026-11-14 from the prototype agent's hand-back.
Everything ran on macOS 27.2.1 (APFS) with the only git on the machine,
`git version 2.54.0 (Apple Git-157)`. Linux was not tested; on Linux `/tmp` is
often a separate tmpfs volume, so the cross-volume copy path would be the
common case there. Scripts and outputs are in
`/private/tmp/claude-501/-Users-stevemorin-c-bitrot-sanitation-p02/3a1af2b4-b3ec-4491-b4da-dfe643a29c2a/scratchpad/freeze-proto/`
(`e1.sh` to `e5c.sh`, each with a `.out`; a reboot can clear that directory).

Terms: W is a linked worktree's directory; "the entry" is git's
administrative entry for it at `<common-dir>/worktrees/<name>/`. "Freeze" is
the two-rename idea: move the entry into `<common-dir>/brot/quarantine/…`,
then move W into a quarantine folder.

## Facts the design must respect (the agent's list, each tied to an observation)

1. The first freeze step can leave `<common-dir>/worktrees/` empty. `git
   worktree prune`, `git gc` and `git worktree remove` of another worktree then
   delete that directory. A restore or rollback must create it again.
2. Moving the entry first is the safe order. Moving W first exposes the entry
   to `git worktree prune` at once (`gitdir file points to non-existent
   location`), and to `git gc` once the entry's `index` mtime is older than
   `gc.worktreePruneExpire` (3 months by default), or at once if the `index` is
   missing. Removal destroys HEAD, index, reflog, private refs and rebase
   state. `git worktree lock` blocks both kinds of removal.
3. In the half-state (entry moved, W in place) W is inert (`fatal: not a git
   repository: (null)`), the branch is free, and rolling back after recreating
   `worktrees/` is exact.
4. While frozen, `git gc` treats nothing in the moved entry as a root. After
   `git branch -D` and `git gc --prune=now` with no backup refs, these were
   LOST: the commit only on the branch, the commit only in the reflog, a
   detached-HEAD commit, a blob staged only in the index, the object behind
   `refs/worktree/saved`, a paused rebase's autostash commit, and an unmerged
   stage-3 blob. A stash made in the worktree survived (`refs/stash` is in the
   common directory). An exact restore needed pins for all of: every reflog id;
   the index as a tree (a ref to a tree keeps its blobs; with unmerged entries
   `git write-tree` fails and a `git mktree` of all stages worked); a copy of
   every `refs/worktree/*` value; and every object id in the entry's state
   files (`ORIG_HEAD`, `AUTO_MERGE`, `REBASE_HEAD`,
   `rebase-merge/{orig-head,onto,autostash,…}`). Untracked and ignored files,
   and a deleted branch's own reflog and config, cannot be pinned by refs.
5. `git status`, `git diff --cached` and even `git fsck` can look clean while
   the restore is broken: a missing staged blob was hidden by the working
   file, and a lost autostash passed `fsck` and then failed `git rebase
   --abort`. Verification would have to check pinned objects directly.
6. A restore whose branch was deleted needs a third step: recreate the branch
   from a recorded tip. Otherwise git reports `No commits yet` with every file
   listed as added.
7. Plain `rename(2)` silently replaces an empty directory at either target.
   `mv` silently nests into any existing directory and exits 0. `mv -n` exits 0
   without doing anything. Only `renamex_np(RENAME_EXCL)` refused every
   collision (`File exists`); it was supported on both APFS volumes tested.
8. A partial restore is dangerous: if the entry rename fails but W's rename
   succeeds, W silently attaches to whatever entry now holds that name,
   including another worktree's index and HEAD. Git also allows two worktrees
   on one branch after a restore.
9. Across two volumes each rename stays on its own volume and works; a
   cross-volume `rename(2)` fails with `Cross-device link`. Neither the
   `gitdir` file nor W's `.git` file changes, with absolute or relative paths.
   `git worktree add --relative-paths` sets `extensions.relativeWorktrees` and
   repository format version 1.
10. No tested copy tool preserved everything. `cp -a` split hard links;
    `rsync -a` and `-aHE` (openrsync, protocol 29) lost extended attributes and
    resource forks, and `-aHE` failed on 0444, 0500 and FIFO items; `ditto`
    kept hard links but blocked on a FIFO; Rust's `std::fs::copy` (which calls
    `fcopyfile(…, COPYFILE_ALL)` on macOS) kept permissions, mtime, extended
    attributes and the resource fork, but follows symlinks, fails on a
    dangling symlink, blocks on a FIFO and copies only files.
11. On a case-insensitive destination every tool tested merged `README` and
    `readme` silently with exit 0: one entry, the first name's casing, the last
    content. Composed and decomposed Unicode names already collide on the
    case-sensitive APFS source.
12. A killed `cp` leaves a truncated file under its final name. Partial and
    half-deleted trees look like valid smaller trees. Nothing on disk records
    completion or verification, so completeness cannot be read from the file
    system alone. In every observed case at least one complete tree existed:
    the source until the delete began, the destination after the copy
    finished.
13. A `uchg` flag or a 0500 directory makes `rm -rf` fail partway, with exit 1
    and some files already deleted. `cp -a` carries both onto the copy.
14. On macOS `fsync` does not guarantee the drive persisted the data;
    `fcntl(F_FULLFSYNC)` does, on APFS (`man 2 fsync`, `man 2 fcntl`). Rust's
    `File::sync_all` and `sync_data` call `F_FULLFSYNC` on Apple targets
    (read from the installed standard library source, not its documentation).
15. The final step of a cross-volume restore, from a staging folder beside
    the original path to that path, is a same-volume rename.

## Not tested

A second git version; Linux (`renameat2(RENAME_NOREPLACE)`, tmpfs); the
partial state of a killed openrsync copy; a Unicode normalization collision
across the copy; ACLs; index edge cases (submodule entries, intent-to-add,
split index); a worktree with no reflog; bisect, merge, cherry-pick and `am`
states; W nested inside the main checkout; directory mtimes in E5.

## Coordinator's reading

The freeze is not "two renames". To survive garbage collection it needs five
kinds of backup refs, an exclusive rename the standard library does not
offer, a branch-recreation step, and a verification that git's own commands
cannot perform. That is more mechanism than the revision it was meant to
simplify.
