# Fixes after round 4 of the deletion design review

Written by the coordinator on 2026-11-14. The owner chose "fix and confirm":
the blockers and majors of round 4 are fixed in the text, and each reviewer
then confirms only the fixes to its own findings. That confirmation cannot
find new problems, so every fix here must be exact, minimal, and must not
disturb text the reviewers already accepted.

Read first, in `/Users/stevemorin/c/bitrot-sanitation-reviews-tmp/`:
`2026-11-14-s9-codex-round4.md`, `2026-11-14-s9-claude-round4.md` and
`s9-triage-round4.md`. Each finding's "smallest change" is the bar.

Work on branch `docs/p05-s9-design-fixes` in
`/Users/stevemorin/c/bitrot-sanitation-s9fix`, on top of `915b66c`. Documents
only. Do not push. Do not touch the two review worktrees
(`bitrot-sanitation-review-s9r4-claude`, `-codex`) or any other directory.

## 1. Blocker: the copy's stability baseline (Codex B1; cross-volume copy)

T4 records a source entry's metadata only after reading it, so a write through
an already-open descriptor between the read and that record passes T7 and T10.

- T4 records the stability fields before reading the content and again after;
  unless both snapshots are equal in every field, the transfer is abandoned
  (the source stays the item). T7 and T10 compare against that validated
  snapshot. The same in R3 for the restore direction (R4, R7 follow).
- Timestamp granularity. A before-and-after comparison is blind to a write
  that lands in the same timestamp tick as the file's last recorded change
  (the "racy timestamp" problem; some filesystems and kernels stamp files with
  a coarse clock, and FAT keeps mtime to 2 seconds). State this and close it
  with one rule: before brot takes the first snapshot of an entry, the entry's
  mtime and ctime must be older than the current time by a stated margin that
  exceeds any timestamp granularity brot supports; brot waits, within a stated
  bound, for an entry that is too fresh, and abandons the transfer if it stays
  fresh. Say why this makes a later write visible. Say plainly what could not
  be tried (APFS has nanosecond timestamps; Linux is untested, V16).
- Tests: the reviewer's deterministic case in P05-TS28 and P05-TS29 (a write
  through an existing descriptor after the final content read and before the
  post-read record must fail the metadata comparison, with no hash mismatch),
  and a fresh-entry case for the margin rule.
- Update §9.6's residual for what remains after the last comparison.

## 2. Blockers: a repository that does not hold its own complete history (Codex B2 and second reviewer B1; branch and remote branch)

Write ONE rule for the whole class, not two patches. A clean that relies on a
backup ref (remote branch, local branch, worktree) is refused, never
overridable, when the repository is any of:

- a partial clone (as today);
- shallow (`git rev-parse --is-shallow-repository` prints `true`);
- borrowing objects: `objects/info/alternates` in the common directory lists
  an object store, or `GIT_ALTERNATE_OBJECT_DIRECTORIES` is set for the call.

Keep the existing refusal key and the count of eight never-overridable keys;
the refusal's message says which of the three cases applied. State the reason
once: a backup ref keeps only objects this repository holds itself. Say where
the predicate is evaluated (stage 4 and the step-10b repeat). Correct §9.6's
sentence "partial clones, where that would not hold, refuse" and FR-DEL-7's
trace. Tests: a depth-1 clone and a `git clone --shared` clone in P05-TS06
(remote branch) and P05-TS11 (worktree), each refusing before any deletion.

## 3. Majors (second reviewer M1 to M4): apply each "smallest change"

- M1: state the `--assume-lost` rule once (it applies exactly when normal
  recovery, under the same lock, reports the object and changes nothing); add
  the three missing states; add the "Other claims" row for a repository that
  cannot be read; correct "five" in P05-TS26 and P05-T15.
- M2: the registry-wide advisory lock for area markers, shared while a
  process is between opening or creating `<machine_id>/` and recording the
  area ID in its row, exclusive for a sweep that checks, unlinks `area.json`
  and removes `<machine_id>/`; the sweep of an `<obj-id>/` runs under that
  object's lock. Say where the lock file lives and that hook paths never take
  it. Add a two-process test.
- M3: a refusal with its own key when an initialized submodule holds commits
  on none of its remotes (`git -C <submodule> rev-list --all --not
  --remotes`), evaluated at stage 4 and in the step-10b repeat, with the
  commits listed in the plan. It is overridable by name, like the other
  "explicitly abandoned" cases; the caller who names it has seen the list.
  Update §9.6 (the limit is now closed) and the `submodules` text.
- M4: `object restore` on a `cleaning` object acts only on a `pending` row
  without `destroy_started_at`; with it, `BROT509`; every other `cleaning`
  case with the lock free, `BROT508`; both point to `doctor --fix`. Align
  §9.4, §9.5 and P05-TS09, P05-TS16.

## 4. The macOS provenance attribute (coordinator check; open verification V14)

Observed on macOS 27.2.1: files created in one session carry
`com.apple.provenance` with one value, a file created by another application
carries a different value, and writing a different value returns success and
changes nothing. As written, an item created under another application than
the one running brot fails verification at T6 and its transfer always
refuses.

Leave attributes the operating system manages itself out of the manifest: a
short, named list (start with `com.apple.provenance`), not a general "could
not set it, so ignore it" rule, which would hide real losses. The names left
out are listed in the `clean` action. Update the manifest table, "Verify
(T6)", §9.6 and V14, and say how the list grows (a P05-T01 spike).

## 5. Minors (second reviewer m1 to m14)

Fix each one that is a clarification, a missing sentence or a test-list
correction, with the reviewer's own wording where it gives one. If a minor
would need a new mechanism or column (m4 is the likely one), do not invent
one silently: choose the smallest honest text (for example, say what the one
column holds and what is reported instead) and tell me.

## 6. What must not change

Everything the reviewers accepted. Do not restructure sections, renumber
steps (add T4a-style sub-steps or wording inside the existing step rather
than shifting T5 to T11 or R1 to R8), rename keys, or "improve" other text.
Owner decisions stand. Update the resolution map
(`docs/reviews/2026-11-14-s9-resolution.md`) with a round-4 section: every
round-4 finding, its disposition and section.

In the P05-T00 note of PROJECTS.md record: round 4 blocked (Codex 2 blockers;
second reviewer 1 blocker, 4 majors, 14 minors); the owner chose "fix and
confirm" on 2026-11-14; the confirmation is each reviewer checking only the
fixes to its own findings.

## 7. Hand-back

Commits (Conventional Commits, each ending with the line
`Claude-Session: https://claude.ai/code/session_01HuEtW5qBg4F1Qg9dnQ8W5b`),
then:

1. For each of Codex B1, Codex B2, second reviewer B1, M1 to M4, the
   provenance issue and m1 to m14: what changed and where (section, step),
   in one or two lines each, written so that the reviewer who raised it can
   check it directly.
2. Anything you ran in a scratch directory to confirm a fact, and its result.
3. Anything the fixes forced you to touch outside the named places.
4. Any finding you could not fix as specified, and why.
