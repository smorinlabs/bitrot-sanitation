# Cleanup, policy, auto-close, reconcile, refusals, and restore

## Front door: `brot status`, `brot sweep`, and `brot check list`

Start with `brot status` and `brot sweep` before dropping down to per-object
`brot object clean`:

```sh
brot status
brot status --details
brot status --explain <obj>
brot sweep --dry-run
brot sweep
brot check list
brot check view K101
```

- **`brot status`** is 100% read-only (never creates or migrates the DB, never
  writes Git indexes, skips cloud `--check-command`). Exits `0` on missing DB
  (`NOT REGISTERED (0 evaluated)`) or findings, and `5` on a behind-schema DB
  (`DB BEHIND`; run `brot doctor --fix`).
- **`brot sweep`** acts only on low-risk reversible items and zero-deletion
  reconciliations within caller authority. It **never** accepts `--force`,
  `--override`, or `--force-agent`. `[clean] policy` governs consent only and
  never widens the safety ceiling.
  - Scope: agents sweep only their own session, verified continuations, and
    *ended* subagents (never live subagents, `inferred`-only `/clear` links,
    `forked_from` parents, or others' orphans; `--session` is view-only for
    agents and `sweep` refuses `BROT402`). Humans at a TTY default to the
    current Git repository and sweep all no-live-owner items (`--all` prompts).
  - Flags: `--dry-run`, `--offline` (zero network), `--local-only` (reads PRs,
    skips remote-branch deletion), `--fetch` (single non-interactive
    `git fetch --no-prune`, `refs/remotes/*` only), `--fail-fast`, `-y`/`--yes`.
  - Exit codes: `0` clean / leftovers / execution-time `raced`; `1` mid-execution
    error; `2` usage/config/consent (`BROT205`); `3` missing explicit scope;
    `4` unattributed or agent `--session` (`BROT402`); `5` behind-schema DB.
- **`brot check list` / `brot check view <id>`** inspect the fixed, read-only,
  non-configurable safety-check registry (`K101`–`K405`), showing all four
  states (`pass`, `block`, `unknown`, `skip`) and each check's `RefusalKey`.
  Drop down to `brot object clean` only for targeted cleans or explicit
  user-approved overrides.

## Inspect policy and guard config

```sh
brot config view --show-origin -o json
brot config validate -o json
```

### Stored `[clean] policy`

Ordered strictest to most autonomous:
`confirm-each` < `confirm-batch` < `auto-low-risk` < `auto` (default) < `direct`.
Project config (`.brot/brot_config.toml`) may tighten policy but never loosen it
(`BROT203`).

| Policy | Confirmation rule | Command after user approves |
|---|---|---|
| `confirm-each` | Every object individually | Show `--dry-run -o json` (`plan_fingerprint`), get approval per object, run one object per call with `--expect-plan <fp> --yes` |
| `confirm-batch` | Once for the batch | Show `--dry-run -o json` (`plan_fingerprint`) for the batch, get approval, run with `--expect-plan <fp> --yes` |
| `auto-low-risk` | Any `soft-risk` item (`low` items run autonomously) | For `soft-risk`: show `--dry-run -o json` (`plan_fingerprint`), get approval, run with `--expect-plan <fp> --yes` |
| `auto` (default) | Non-TTY runs proceed when checks pass; explicit `--no-input` without `--yes` fails `BROT205` | Run normally (pass `--yes` when non-interactive/TTY permits); report every clean, mode, restore path, and accepted soft risk |
| `direct` | Promptless even on a TTY or `--no-input` when checks pass | Run normally; hard stops still apply and are never bypassed |

`--expect-plan <fp>` binds execution to the exact previewed plan (`BROT509` on
drift; bare `--yes` or `--on-behalf-of user --yes` without `--expect-plan <fp>`
is refused `BROT205` under non-TTY confirmation policies). `--on-behalf-of user`
is an audit hint only and never weakens policy. Never pass `--expect-plan <fp>
--yes` or `--on-behalf-of user` without explicit user approval in this session.

An interactive human using `object clean` with table output can enter `d`
to see the same plan again in full. The next prompt still defaults to No.
With `confirm-each` the decision covers the current object. With
`confirm-batch` it covers only the eligible objects shown together.
Report the actual outcome and available restore command for each ID.
A batch can partially succeed. Skipped IDs have no new cleanup result.
For scripts use the structured output and the existing approval rules above.

### Non-blocking auto-close capture (`[close]`) and `brot reconcile`

- **`[close]` (`auto-close-capture` capability):** Enabled by default
  (user/system-only) on `PostToolUse` independent of `[guard]`. When a
  recognized external delete/close/merge succeeds (`X101`–`X305`, `UX001`–`UX999`),
  verified local closes mark matching tracked objects `cleaned`
  (`action = clean-hook`, `close.verified = "verified"`), while unverified
  remote closes record `close.verified = "unverified"` without prematurely
  marking the object `cleaned` (`close.bypass = true` if `keep` or open blockers
  were bypassed). Audit with `brot object list --bypassed` and
  `brot object list --unverified-close`.
- **`brot reconcile` (`reconcile` capability):** Synchronizes registry state to
  reality across three passes: (1) `--verify-only` confirms `unverified` hook
  closes or reopens false closes (`reconcile-reopen`), (2) `--open-only` marks
  vanished open items `gone` / merged PRs `cleaned` without running cloud
  `--check-command`, and (3) SLA reporting (`--older-than <dur>`, `--past-sla`;
  project config may tighten SLAs shorter only). Always preview with
  `brot reconcile --dry-run` first; override network checks with `--local-only`
  or `--network`. For an `unverified` hook close, run
  `brot reconcile --verify-only` rather than `brot object mark-cleaned` so
  verification and bypass metadata stay intact.

## Handoffs between local sessions

Use `brot handoff list -o json` to find your objects and assignments. Inspect
an inherited object by exact ID with `brot handoff list <obj> -o json`.
The `owners` field lists direct owners. An object's visibility in another
session is insufficient authority. Keep the calling session's own identity.
In a nested harness, check `ambient_sessions` in `brot session current -o json`.
If it lists several sessions, put the worker's own, as
`BROT_SESSION=<harness>:<id>`, in front of each `brot` command.

- A worker can finish without cleanup. Run
  `brot handoff complete <obj> --reason "Assigned work finished" --evidence "PR 42 merged"`
  to leave an attributed receipt. Read the receipt ID in `recorded`. The
  parent can retrieve it even after the worker exits.
- An owner can use `brot handoff assign <obj> --to ses_2 --reason "Finish the fix"`
  or withdraw with `brot handoff revoke <obj> --reason "Work resumed"`.
  Use the real local worker ID. For multiple users, preserve other workers'
  blockers until each finishes. An assignment does not create a blocker.
- `[clean] ownership` defaults to `balanced`. Only an explicit assignment or
  a user instruction about the exact target can support a claim. Record the
  latter with `--on-behalf-of user`. In `strict` mode leave a completion
  receipt. In `permissive` mode a reasoned claim needs neither assignment.
  All modes preserve the independent consent and data checks.
- For targeted cleanup of a Git worktree or branch, use
  `brot handoff claim <obj> --reason "Assigned cleanup" --evidence "PR 42 merged" --head <sha>`
  with the actual full head commit. No hook or prior registration by the
  worker is required. A claim also reports completion. Check `recorded`
  against `candidate`. On deferral, keep the object and report the reason.
- If a PR merged since the last check, `brot blocker evaluate --object <obj>`
  refreshes just that object's checked conditions. Retry the claim once if
  they pass. Leave other sessions' holds in place. A verified continuation
  can release its own hold.
- Use the exact object's `archive` or `backup-ref` preview with
  `brot object clean <obj> --dry-run -o json`. After explicit approval run
  `brot object clean <obj> --yes --expect-plan <fp>` using the matching
  `clean.plan_fingerprint`. Reject changed tips or effects. No overrides,
  hard deletion, sweeps or adoption through a claim. A completed handoff
  never means the artifact is gone. Verify the final Git and registry state.

## Defer cleanup of a worktree still in use

A completed task can still have an active worktree. The agent may exit
while its parent shell still needs a subdirectory for the next command.
Never kill a process, end a session or bypass a refusal to release a tree.
Check `brot watch create --help` for support. If unavailable, leave the
objects intact and report why cleanup is pending.

* Use `--path-unused DIR` alone to **record** when a directory appears
  free. The first scan can qualify. This does not authorize deletion.
* Prefer `--session-ended ses_2` for a known owning session with reliable
  end events. Check `brot session view ses_2 -o json` and object ownership.
  A completed response does not end the session.
* Use `--pid 12345` only for a verified process whose exit matters.
  Check its start time in the preview. Never guess a shared server PID.
  Do not require the parent shell to exit if it can just leave the tree.
* Require both a session end and a specific process exit by combining
  the two options. `--any` applies only to the PID group. Never substitute
  a timeout for a required exit.
* Use `brot watch inspect --object obj_12` to check the linked worktree,
  its private Git directory, owners and verified continuations. Plain
  `brot watch inspect --path ./build-output` lacks the ownership graph.
  A visible shell anywhere inside can block. Unknown evidence means stop.

For a recorded decision, check create help for the specific option.
Choose one standalone trigger with the default record action. Register
before the event. These examples refer to separate watches.

* `brot watch create --blocker-cleared blk_1 --detach` waits for one
  open blocker to be resolved or pass a check. It runs no check itself.
* `brot watch create --handoff-completed obj_12 --worker ses_2 --detach`
  waits for that assigned worker to report completion. Its session and
  shell can still be using the worktree.
* `--pr-merged obj_3 --head <full-commit-id>` needs a registered PR
  and the exact source commit reviewed. Only an authorized network
  reconciliation can verify it. Never enable network access just to
  satisfy a watch. A closed PR or cleared blocker is insufficient.

Use `brot watch wait watch_1 --timeout 5m -o json` outside the releasing
session. Read the receipt and recheck use, policy and approval before
cleanup. Never run a watch from a hook or register an external callback.

For observation alone, first check `brot watch wait --help` and the new
options in create help. An independent agent outside the tree can run
these commands with the registered object and returned watch ID.

```sh
brot watch create --object-unused obj_12 --unused-for 10s --detach
brot watch wait watch_1 --timeout 5m -o json
```

The second command blocks the caller until a result or a local timeout.
Exit 124 leaves the watch unchanged. Inspect `brot watch explain watch_1`
before waiting again. Do not block on your own session ending or a tree
you still occupy. Detach and report the ID instead. A completed observation
permits a fresh preview only. It never grants approval. Reuse the same
`--idempotency-key` on retries of a keyed registration.

For an approved local cleanup, start outside the worktree (K305). Verify
the merged commit, contents, owners and both object IDs. For example,
preview a worktree and its local branch while the owning session finishes.
Omit the second object to preserve the branch.

```sh
brot watch create --session-ended ses_2 --action clean \
  --object obj_12 --object obj_13 --expires-in 2h --dry-run -o json
```

Review `watch.action.pair`, the trigger, policy and objections. Only with
explicit user approval for those exact effects, repeat the same request
replacing `--dry-run` with `--expect-plan "$fingerprint" --yes --detach`.
Use the reviewed `watch.plan_fingerprint` as `fingerprint`. Detach so the
session can finish. Leave timeout evaluation off if the event is required.
Never schedule an external callback or a substitute background script.

Report the ID, deadline, targets and wait reason. Use
`brot watch view watch_1` and `brot watch history watch_1` to verify the archive before
reporting branch cleanup. `watch run --once` can execute the action.
Never replay a partial or uncertain result.

## Explicit local preservation

Only when the user wants reversible parking or local archival, preview one
validated target with `brot object clean <obj> --preserve-local --dry-run -o json`.
Check `clean.objects[].preservation` for publication evidence, protection,
the local bundle and recovery. Report unique or uncertain work prominently.
A local copy cannot protect against losing the machine. Use the exact approved
`--yes --expect-plan <fp>` with `--preserve-local`. Verify worktree success
before previewing the branch. Stop on any blocker. Never substitute force.
A terminal owner can issue a single 15-minute grant for that plan with
`--delegate-to <session>`. Use your own detected session. This grants no
other cleanup, restore or purge rights. Unattended sweeps remain separate.

## Cleanup sequence

1. **Plan:** Run `brot object clean <obj> --dry-run -o json` (never omit
   `--dry-run` when previewing; `-o json` only selects format). Read
   `plan_fingerprint`, `effective_policy`, `risk_class` (`low`, `soft-risk`,
   `hard-stop`), `mode`, touched paths/refs, `ignored_loss` (structured `.env` /
   stateful / non-allowlisted ignored files), `restore_command`,
   `preserved_branch` (for PRs), `pre_gate_refusals[]`, and `refusals[]`.
2. **Confirm when required:** Under `confirm-each`, `confirm-batch`, or
   `auto-low-risk` on a `soft-risk` item, present the plan and wait for explicit
   user approval.
3. **Execute:** Run `brot object clean <obj>` (adding `--expect-plan <fp> --yes`
   after user approval under confirmation policies, or `--yes` when `auto`/
   `direct` permits; one object per command under `confirm-each`). Positively
   verified absent targets converge cleanly with `outcome: "already-gone"`.
4. **Report:** State every cleaned object, `mode`, `effective_policy`, any soft
   risk accepted, `preserved_branch` (for PRs), and the actual `restore_command`
   from `brot` when present (for macOS `trash`, report manual Trash recovery).

## Modes by object type (`[delete.mode-by-type]` and `--mode`)

| Type | Soft modes (`low` risk when checks pass) | Hard mode (`soft-risk`) | Notes / restore |
|---|---|---|---|
| `file`, `directory` | `quarantine` (default), `trash` (macOS) | `hard` | `quarantine`: `brot object restore <obj>`; `trash`: restore manually from macOS Trash (no `brot object restore`); `hard`: irreversible |
| `worktree` | `archive` (default for live worktrees; HEAD backup ref + patches + non-ignored untracked files), `backup-ref` (HEAD ref only; fallback for stale entries) | `hard` | Git-ignored files (e.g. `.env`) are deleted and excluded from the archive. Report every path in the `Permanent loss` section of the human `--dry-run` plan. Ignored nested repos are handled safely under `ignored-nested-repositories`. Restore with `brot object restore <obj>` |
| local `branch` | `backup-ref` (default; pins `refs/brot/backup/<id>/<n>`) | `hard` | Auto-checks GitHub PR merges when `[clean] check-pr-merge = "auto"`. Restore with `brot object restore <obj>` |
| remote `branch` | `backup-ref` (default for GitHub remotes: verifies default-branch guard and merged PR at exact remote SHA, fetches backup ref, deletes with `--force-with-lease`; already-absent remotes mark cleaned without creating a backup), `print` (default for non-GitHub remotes: local-only, prints leased push without checking default branch or running it) | `hard` (verifies default-branch guard, leased push without local backup ref) | Executing modes (`backup-ref`/`hard`) hard-stop on default branch (`BROT504:default-branch`); in `print` mode verify the branch is not default before acting. Restore `backup-ref` with `brot object restore <obj>` |
| `pr` | `close` (sole valid mode; runs `gh pr close` without deleting head branch) | — | Open PRs refuse `BROT504:pr-open` until overridden; records `preserved_branch` |
| `cloud` | print-only (never executed by `brot`) | — | See `brot skill view cloud -o table`; mark done with `brot object mark-cleaned <obj>` |

Project config may select soft modes in `[delete.mode-by-type]` and cannot set
`hard` or loosen `print` to `backup-ref` (`BROT203`).

## Restoring soft-deleted objects

```sh
brot object restore <obj>
```

Restores quarantined files/directories, archived worktrees, backed-up local
branches, and `backup-ref` remote branches (not macOS `trash`). Refuses with
`BROT507` if the destination or branch already exists, or `BROT509` if backup
verification fails.

## Refusals and overrides

Decide by error code and JSON fields (`code`, `outcome`, `risk_class`, and each
key in `refusals[]`), not message prose (except distinguishing `BROT502` below):

| Code / class | Meaning | Required action |
|---|---|---|
| Overridable checks (`soft-risk` in `refusals[]`) | Type/sanity refusals such as `BROT504:dirty-tree`, `BROT504:unpushed-commits`, `BROT504:unmerged`, `BROT504:pr-open`, `BROT504:pr-closed-unmerged`, `BROT506:stateful-file`, or `BROT503:unevaluated-blocker` | Re-evaluate stale blockers first; otherwise show the exact refusal key(s) from `refusals[]` and terminal command `brot object clean <obj> --force --override <key>` |
| `hard-stop` (`BROT504:locked`, `BROT504:default-branch`, operation in progress, checked-out branch, partial clone) | Never bypassed under any policy, including `direct` | Report reason verbatim, state what clears it, and stop |
| `BROT505` (`hard-stop`) | Deny-listed protected path | Final. Report it and show no force command |
| `BROT503` | Open blockers, `needs_validation`, pinned `keep`, already cleaned/gone, or stale worktree with `--mode archive` | Resolve every named cause (validate, resolve blockers, change mode, or re-register) |
| `BROT502` (stale state, exit 5) | Target changed during checks; nothing destructive ran | Never retry blindly — handle per case below |

`BROT502` cases:

- `recorded as gone; there is nothing left to clean` → report it gone; do not retry.
- `a clean would record it as gone; nothing was written` → dry-run preview of a vanished item; a real clean only records it gone.
- `corrected, run the clean again` → re-run `--dry-run -o json`, re-apply `[clean] policy` consent, then clean.
- `dry run: nothing was written` → run report-only `brot doctor` first to inspect pending status/recovery updates, then `brot doctor --fix` once reviewed (note: `doctor --fix` also finishes interrupted clean/purge recoveries), then re-run `--dry-run -o json`.
- `its existence changed while it was checked` / `nothing was written` → inspect the path, tell the user, do not retry blindly.

**`--force-agent`** clears overridable refusals without a terminal. Never use it
on your own; only use it when the user explicitly requests it, quoting their
request as `--reason` and passing the exact key(s) from `refusals[]`:

```sh
brot object clean <obj> --force-agent --override BROT504:dirty-tree --reason "user approved deleting scratch changes"
```

## Orphaned objects, external cleans, and purging

- **Orphaned objects:** Ask the user before adopting (`brot object adopt <obj>`
  or `brot session adopt <ses>`). Never clean an unadopted orphan.
- **Cleaned outside `brot`:** Inspect `brot object view <obj>` first — if a
  post-tool hook already recorded `status = cleaned` with `close` metadata, do
  **not** run `brot object mark-cleaned` (it clears hook close/bypass metadata);
  use `brot reconcile --verify-only` instead. Only when still outstanding after
  manual removal, run `brot object mark-cleaned <obj> --note "removed manually"`.
- **Purging:** Never run `brot quarantine purge` or `brot maintain` unless the
  user asks. Inspect held items and backup refs with `brot quarantine list`.
  By default `[delete] auto-purge = "notify"` (read commands never spawn
  background writers); JSON output emits `"maintenance_due": true` when expired
  (`14d`) or over-cap (`10GiB`) items are ready for `brot maintain` (users can
  opt into `"on-write"` / `"background"` on write commands, or `"off"`).

## See also

- `brot skill view cloud -o table` — cloud object delete/check workflow
- `brot skill view end-report -o table` — end-of-session checklist
- `brot object clean --help` — full flag reference
