# brot CLI usability review — 2026-12-17 (debug build of branch docs/readme-and-setup-guide @ b5cc8a7; its crates/ and src/ are identical to origin/main @ 2ab2df1)

Scope: the `brot` CLI's first-run, error, and clean/restore experience. Not reviewed: docs/setup.md prose, hook output inside agents, worktree/branch/PR/cloud flows.
Method: hands-on runs against a throwaway BROT_DB / XDG dirs, piped (non-TTY) and under script(1) (TTY). Cross-checked against CONFORMANCE.md and docs/design.md.

## High
1. Usage errors drop clap's guidance — crates/cli/src/lib.rs:552 `usage_error` keeps only line 1.
   Evidence: `object regster` / `object show` → no "similar subcommand" tip; `--status bogus` → no possible values; hint always `run 'brot --help'`.
   Fix: carry clap's SuggestedSubcommand / SuggestedArg / ValidValue context into the message or hint; point the hint at the failing subcommand's help (`brot object update --help`).
2. Clean refusals are revealed one at a time, and rendered differently by target count.
   Evidence: `clean obj_1 --dry-run` (open blocker) → error BROT503, exit 5; resolve → second BROT503 (needs validation). `clean obj_4 obj_1 --dry-run` → per-object "refused … policy/risk" lines plus a plan for the other.
   Fix: run all pre-gates in dry-run and list every refusal per object; render single-target the same as multi-target.

## Medium
3. Already-gone target: first clean → BROT502 "corrected, run the clean again"; following that advice → BROT503 "is gone and cannot be cleaned" (exit 5).
   Fix: treat a vanished target as reaching the goal — report "obj_3 is already gone; marked gone" with exit 0 (or a distinct non-error), and never say "run again" when the rerun can only fail.
4. Registering a nonexistent path succeeds silently as `active` (file/directory types). Contrast: file-vs-directory mismatch is caught nicely.
   Fix: warn on stderr ("path does not exist yet") or record status `gone` immediately.
5. `VALIDATION_LABEL` ("auto-detected; verify before cleanup", crates/core/src/service/scope.rs:36) is shown for every needs-validation object, including manual unattributed registrations, in an unheaded section appended to `blocker list` (shown even after "no unresolved blockers").
   Fix: give the section a heading ("Needs validation (N):") and word the label by source ("registered without a session; run brot object validate obj_2").
6. Internal effect text leaks into plans: `effect: Quarantine root=/path`; dry-run `capture:` shows a literal `<n>` and a UUID directory; one path printed 3x.
   Fix: human phrasing ("will move to quarantine"), shorten repeated paths, hide capture internals unless -v.

## Low
7. Unattributed hint ("run it from an agent session or a terminal") omits `--session` / `BROT_SESSION`, the scripted route.
8. First command on a new machine being `brot doctor` (README "Verify" step) prints "no database … run 'brot doctor --fix' to create it", while README says --fix is for upgrades; any other command creates the DB anyway.
9. `brot doctor --fix` ends with "no changes" after a long hook report; a one-line summary of what was fixed/created first would help.

## Checked and dropped
- Declined prompt → BROT205 exit 2: mandated by CONFORMANCE.md R8.1.

## Corrections after verification (same day)
- F8 (first-run doctor): worse than first written. With no database, `brot doctor` prints only the one line and skips the hook report.
- F9 (`doctor --fix`): the first line already says `schema migrated (v0 → v7)`; only the wording and the final `no changes` mislead.
- F3 (vanished target): applies to `file`/`directory`. A `gone` worktree that git still lists stays cleanable (stale entry prune), and a `gone` cloud object has its own `mark-cleaned` hint (design P09-T10).
- F6 (plan output): `effect:` is the only description of some actions (`GitBackupRefs`, `GitWorktreeArchive`); word it, do not hide it.
- F7: `--session <harness>:<invented-id>` works but silently creates an active session row; the hint should point to a live session.
- Plugin: `plugins/brot/compat.toml` pins `brot = ">=0.9.0, <0.10.0"`, and the skill text never mentions `BROT502`.

Plan: `docs/plans/2026-12-17-p26-cli-usability.md`.
