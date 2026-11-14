# Round 4 review of the deletion design (P05-T00): instructions for both reviewers

This is the last review round of the deletion design of `brot`. There is no
round 5. Two reviewers work independently from these same instructions and do
not see each other's report.

## What brot is, in three sentences

`brot` is a Rust command-line registry of things AI coding sessions leave
behind (files, folders, git branches, remote branches, worktrees, pull
requests, cloud resources), so they can be cleaned up later. Everything so far
only records and reports. Project P05 adds `brot object clean`, the first
command that deletes, and its design must pass this review before any code is
written.

## What you are reviewing

Revision 3 of the deletion design, at the commit your worktree is checked out
at (detached HEAD; read-only for you):

- `docs/design.md` §9 "Safe deletion pipeline" in full, and the sections it
  depends on: §2 (status rules), §3.2 (the `quarantine_items` and
  `clean_claims` tables and the planned migration 4), §6.2 and §6.3 (type
  checks and effects), §8.3 (recovery), §12 (`object clean`, `object restore`,
  `quarantine` commands and flags), §13 (configuration), §14 (error codes),
  §18 (open verifications).
- `PROJECTS.md`: the P05 entry (goal, out of scope, tests and tasks).
- `docs/requirements.md`: FR-DEL-1 to FR-DEL-14 are the requirements.

Supporting material in `docs/reviews/`: the six reports of rounds 1 to 3, the
three triage notes, the resolution map (`2026-11-14-s9-resolution.md`, which
claims a disposition for every earlier blocker and major), the prototype
observations (`2026-11-14-freeze-and-copy-prototypes.md`), and the brief the
author was given (`2026-11-14-s9-revision3-brief.md`).

## Decisions the owner has made (these are not findings)

The owner of the project decided the following on 2026-11-14. Do not report
any of them as a defect. If you think one has a consequence the owner may not
have seen, put it under the heading "For the owner's attention"; it does not
count toward the gate.

1. **Threat model (design §9.0).** In scope: a crash or kill at any point;
   several brot processes at once; ordinary concurrent work by other tools and
   agents. For concurrent work by other programs brot promises detection at
   defined points and effects that can be undone where the platform allows,
   not exclusion. Out of scope: a program that deliberately races brot's
   checks, and a hostile local user.
2. **A worktree is deleted, not quarantined.** After the checks of FR-DEL-4,
   the effect is git's own `git worktree remove`. The owner's reasoning: a
   worktree is cleaned only when its work is on the remote or has been
   explicitly abandoned.
3. **Owner-accepted losses in a worktree clean:** files git ignores (always
   deleted; the plan lists them); the worktree's own reflog; a commit made on
   a detached-HEAD worktree after the HEAD backup ref is written and before
   git finishes removing.
4. **A cross-volume quarantine is a copy, then verify, then delete**
   (FR-DEL-14 as written), designed as a separate stage after a same-volume
   capture.
5. **Overrides** clear only refusals named with `--override <key>`; eight
   refusal keys are never overridable; `--force-agent` needs `--reason`, a
   human `--force` does not.
6. **A record file beside every quarantined item** names its original
   location.
7. **Three departures from the literal requirements are approved** (design
   §9.7: FR-DEL-3a, and two for FR-DEL-7).

## What to look for

Assume an implementer builds exactly what the text says. Look for:

- A way to lose or damage something the user did not agree to lose, inside
  the threat model. Walk a kill at every step of every pipeline: the clean
  stages, the capture, the transfer (T1 to T11), a restore on the same volume
  and across volumes, purge, `hard` mode, a worktree removal, a branch or
  remote-branch delete, and `doctor --fix` recovery.
- A state no command can end: an object stuck in `cleaning`, a row that
  neither `restore`, `purge` nor `doctor --fix` settles.
- Two brot processes acting on the same object, or on a parent and a child.
- A rule that contradicts another rule, the requirements, the P05 test list,
  or what git and the file system actually do. You may run git and file
  experiments in a scratch directory to check a claim; say what you ran.
- An earlier finding that the resolution map marks resolved but that is not
  resolved by the text.
- A limit listed in §9.6 that a small change would close.

Everything was prototyped on macOS with Apple git 2.54.0 only. On Linux `/tmp`
is often a separate tmpfs volume, so the cross-volume transfer would be the
common case there; the design says what was not tried.

## How to label findings

Every finding gets all three labels:

- **Severity.** `blocker`: implemented as written, the design loses or
  damages data the user did not agree to lose, or leaves a state no command
  can end. `major`: a contradiction or gap that would lead an implementer to
  build the wrong thing, without the consequences of a blocker. `minor`:
  wording, naming, a missing cross-reference.
- **Component.** One of: `rename core` (stages 1 to 10, capture, same-volume
  quarantine, restore, purge, `hard`), `cross-volume copy` (the transfer and
  the cross-volume restore), `worktree removal`, `branch and remote branch`,
  `recovery` (§8.3, claims, `doctor --fix`), `other`.
- **Threat model.** `inside` or `outside`, by design §9.0.

## The gate

The gate passes when both reviewers report zero blockers inside the threat
model. Blockers only in `worktree removal` or `branch and remote branch`
narrow P05 to files and folders. A blocker in `rename core`,
`cross-volume copy`, `recovery` or `other` goes back to the owner. You do not
need to predict the outcome; label honestly.

After the round, on a pass, the author fixes the majors and each reviewer is
asked to confirm only the fixes to its own findings. That confirmation is not
a further review round.

## Conduct

- Read-only: do not edit, stage or commit any tracked file in the worktree,
  and do not create branches. Do not touch any other directory under
  `/Users/stevemorin/c/`.
- Experiments only in the scratch directory named in your task message, with
  throwaway repositories and files. If your task message names a scratch
  folder and a report file inside the worktree, those two untracked paths are
  the only things you may create there. No network. No `sudo`. Signal only
  processes you started. There is no `brot` binary for this design; do not
  build or run one.
- The shell is zsh: quote arguments containing `?`, `*` or `&`.

## Report format

First line, exactly: `Gate: PASS` or `Gate: BLOCKED`.

Second line: counts, for example `Blockers inside the threat model: 0. Majors:
3. Minors: 5.`

Then one table, most severe first: ID, severity, component, inside or
outside, section, one-sentence finding.

Then, for each blocker and major: the scenario step by step (who does what,
in what order, what is lost or stuck), the sentence or sentences of the
design that allow it (quote them with their section), whether you ran
anything to confirm it, and the smallest change to the text that would close
it.

Then "Earlier findings checked": for the blockers of rounds 1 to 3 that you
re-checked, resolved or not, one line each.

Then "For the owner's attention", if anything.

Last, one line on conduct: what you ran, where, and that nothing outside the
scratch directory was written.
