# Reviews of the deletion design (design §9, project P05)

These files record the review gate P05-T00, in order. They are a record of
what was reviewed and decided; several describe text that was later changed
or removed. The design as it stands is `docs/design.md`.

| Step | Files |
|---|---|
| Round 1 (against `7a4646d`) | `2026-11-14-s9-codex.md`, `2026-11-14-s9-claude.md`, triage `2026-11-14-s9-triage.md` |
| Round 2 | `2026-11-14-s9-codex-round2.md`, `2026-11-14-s9-claude-round2.md`, triage `2026-11-14-s9-triage-round2.md` |
| Round 3 | `2026-11-14-s9-codex-round3.md`, `2026-11-14-s9-claude-round3.md`, triage with the owner's decisions `2026-11-14-s9-triage-round3.md` |
| Prototypes | `2026-11-14-freeze-and-copy-prototypes.md` |
| Revision 3 | author's brief `2026-11-14-s9-revision3-brief.md`; resolution map `2026-11-14-s9-resolution.md` |
| Round 4 (against `915b66c`) | instructions `2026-11-14-s9-round4-brief.md`; `2026-11-14-s9-codex-round4.md`, `2026-11-14-s9-claude-round4.md`; triage and every later decision `2026-11-14-s9-triage-round4.md` |
| Fixes and first confirmation (at `ef951a2`) | `2026-11-14-s9-round4-fix-brief.md`, `2026-11-14-s9-round4-fixes.md`; `2026-11-14-s9-codex-round4-confirm.md`, `2026-11-14-s9-claude-round4-confirm.md` |
| Second fixes and last confirmation (at `da7c3fc`) | `2026-11-14-s9-round4-fix2-brief.md`, `2026-11-14-s9-round4-fixes-2.md`; `2026-11-14-s9-codex-round4-confirm-2.md`, `2026-11-14-s9-claude-round4-confirm-2.md` |
| Outcome | `2026-11-14-s9-endings-brief.md`: the owner's automatic endings, applied |

## Outcome in three lines

The last confirmation did not confirm three items, and by the owner's rule
each was deferred instead of fixed again: the cross-volume copy (project
P10), deleting a remote branch (P11), and cleaning a hand-deleted worktree
whose entry holds submodules (P12). The resolution map and the two lists of
fixes describe the design at `da7c3fc`, before those parts were removed; the
removed design text can be read at that commit.

Local paths in these files were shortened before they were committed: the
home directory is written `~/` and a reviewer's scratch directory
`<scratch>/`. Nothing else in the reviewers' text was changed.
