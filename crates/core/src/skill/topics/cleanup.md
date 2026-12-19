# Cleanup, policy, refusals, restore, and adoption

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
| `confirm-each` | Every object individually | Show `--dry-run`, get approval per object, run one object per call with `--on-behalf-of user --yes` |
| `confirm-batch` | Once for the batch | Show `--dry-run` for the batch, get approval, run with `--on-behalf-of user --yes` |
| `auto-low-risk` | Any `soft-risk` item (`low` items run autonomously) | For `soft-risk`: show `--dry-run`, get approval, run with `--on-behalf-of user --yes` |
| `auto` (default) | Non-TTY clean plans proceed when checks pass | Run normally; report every clean, mode, restore command, and accepted soft risk |
| `direct` | Promptless even on a TTY when checks pass | Run normally; hard stops still apply and are never bypassed |

Never pass `--on-behalf-of user` without explicit user approval in this session.

## Cleanup sequence

1. **Plan:** Run `brot object clean <obj> --dry-run -o json`. Read
   `effective_policy`, `risk_class` (`low`, `soft-risk`, `hard-stop`), `mode`,
   touched paths/refs, ignored files that will be deleted, `restore_command`,
   `preserved_branch` (for PRs), and every refusal key.
2. **Confirm when required:** Under `confirm-each`, `confirm-batch`, or
   `auto-low-risk` on a `soft-risk` item, present the plan and wait for explicit
   user approval.
3. **Execute:** Run `brot object clean <obj>` (adding `--yes` if the agent shell
   has a TTY and policy permits, or `--on-behalf-of user --yes` after approval;
   one object per command under `confirm-each`).
4. **Report:** State every cleaned object, `mode`, `effective_policy`, any soft
   risk accepted, `preserved_branch` (for PRs), and exact `brot object restore <obj>`
   command for anything soft-deleted.

## Modes by object type (`[delete.mode-by-type]` and `--mode`)

| Type | Soft modes (`low` risk when checks pass) | Hard mode (`soft-risk`) | Notes / restore |
|---|---|---|---|
| `file`, `directory` | `quarantine` (default), `trash` (macOS) | `hard` | `quarantine`: `brot object restore <obj>`; `trash`: restore from Trash; `hard`: irreversible |
| `worktree` | `archive` (default for live worktrees; HEAD backup ref + patches + non-ignored untracked files), `backup-ref` (HEAD ref only; fallback for stale entries) | `hard` | Git-ignored files (e.g. `.env`) are deleted and not archived; report every `ignored, deleted` line from `--dry-run`. Restore with `brot object restore <obj>` |
| local `branch` | `backup-ref` (default; pins `refs/brot/backup/<id>/<n>`) | `hard` | Auto-checks GitHub PR merges when `[clean] check-pr-merge = "auto"`. Restore with `brot object restore <obj>` |
| remote `branch` | `backup-ref` (default for GitHub remotes: verifies merged PR at exact remote SHA, fetches backup ref, deletes with `--force-with-lease`), `print` (default for non-GitHub remotes: prints leased push without running it) | `hard` (leased push without local backup ref) | Default branch is a hard stop (`BROT504:default-branch`). Restore `backup-ref` with `brot object restore <obj>` (pushes backup ref back if remote is absent) |
| `pr` | `close` (sole valid mode; runs `gh pr close` without deleting head branch) | — | Open PRs refuse `BROT504:pr-open` until overridden; records `preserved_branch` |
| `cloud` | print-only (never executed by `brot`) | — | See `brot skill view cloud`; mark done with `brot object mark-cleaned <obj>` |

Project config may select soft modes in `[delete.mode-by-type]` and cannot set
`hard` or loosen `print` to `backup-ref` (`BROT203`).

## Restoring soft-deleted objects

```sh
brot object restore <obj>
```

Restores quarantined files/directories, archived worktrees, backed-up local
branches, and `backup-ref` remote branches. Refuses with `BROT507` if the
destination or branch already exists, or `BROT509` if backup verification fails.

## Refusals and overrides

Decide by error code and JSON fields (`code`, `outcome`, `risk_class`), not
message prose (except distinguishing the `BROT502` cases below):

| Code / class | Meaning | Required action |
|---|---|---|
| `BROT504:*` (`soft-risk`) | Overridable check failure (`dirty-tree`, `unmerged`, `unpushed`, `pr-open`, `pr-closed-unmerged`, escaping symlink, etc.) | Show refusal and exact terminal override: `brot object clean <obj> --force --override BROT504:dirty-tree` |
| `hard-stop` (`BROT504:locked`, `BROT504:default-branch`, operation in progress, checked-out branch, partial clone) | Never bypassed under any policy, including `direct` | Report reason verbatim, state what clears it, and stop |
| `BROT505` (`hard-stop`) | Deny-listed protected path | Final. Report it and show no force command |
| `BROT503` | Open blockers, `needs_validation`, pinned `keep`, already cleaned/gone, or stale worktree with `--mode archive` | Resolve every named cause (validate, resolve blockers, change mode, or re-register) |
| `BROT502` (stale state, exit 5) | Target changed during checks; nothing destructive ran | Never retry blindly — handle per case below |

`BROT502` cases:

- `recorded as gone; there is nothing left to clean` → report it gone; do not retry.
- `a clean would record it as gone; nothing was written` → dry-run preview of a vanished item; a real clean only records it gone.
- `corrected, run the clean again` → re-run `--dry-run`, re-apply `[clean] policy` consent, then clean.
- `dry run: nothing was written` → run `brot doctor --fix` (updates records, deletes nothing), then re-run `--dry-run`.
- `its existence changed while it was checked` / `nothing was written` → inspect the path, tell the user, do not retry blindly.

**`--force-agent`** clears overridable refusals without a terminal. Never use it
on your own; only use it when the user explicitly requests it, quoting their
request as `--reason`:

```sh
brot object clean <obj> --force-agent --override BROT504:dirty-tree --reason "user approved deleting scratch changes"
```

## Orphaned objects, external cleans, and purging

- **Orphaned objects:** Ask the user before adopting (`brot object adopt <obj>`
  or `brot session adopt <ses>`). Never clean an unadopted orphan.
- **Cleaned outside `brot`:** Record with `brot object mark-cleaned <obj> --note "removed manually"`.
- **Purging:** Never run `brot quarantine purge` unless the user asks. Inspect
  held items and backup refs with `brot quarantine list`.

## See also

- `brot skill view cloud` — cloud object delete/check workflow
- `brot skill view end-report` — end-of-session checklist
- `brot object clean --help` — full flag reference
