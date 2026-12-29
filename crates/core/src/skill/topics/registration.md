# Registration and status

## What hooks register automatically

When harness hooks are active, `brot` captures creations from supported tool
calls as `needs_validation`:

- worktrees (`git worktree add`, Claude Code `EnterWorktree`);
- branches (`git checkout -b`, `git switch -c`, `git branch <name>`);
- pull requests (`gh pr create`; on Antigravity `PostToolUse` omits command stdout,
  so register PRs created there by hand);
- newly created files outside a git work tree where the harness reports
  create-vs-update (Claude Code `Write`, Borg One `Write` when `file_created`
  is `true`, OpenCode `write`, Antigravity `write_file` / `write_to_file`
  without `Overwrite`/`Append`, DeepSeek Harness `write` create and
  `str_replace_editor` create; harness paths such as `~/.gemini`, `~/.opencode`,
  `~/.local/state/opencode`, `~/.pi`, and `~/.dsh` are excluded by default).

Explicit `brot` calls attribute automatically to the current session via the
agent's own environment variable, such as `CLAUDE_CODE_SESSION_ID` or
`CODEX_THREAD_ID`. Agents without `brot` hooks, such as Goose, Cursor, GitHub
Copilot, and Amp, are recognized this way too. Unattributed callers can target a
live session with `--session <id>` from `brot session list`.

If another agent started you, `brot` may find both sessions and stop with
`BROT402` (`multiple harness sessions are present`). The hint lists the exact
`BROT_SESSION=<harness>:<id>` values. Put your own, not the one of the agent
that started you, in front of that one command. Do not export it, because agents
you start would inherit it.

## Validating hook captures (`needs_validation`)

Hook-captured objects carry `needs_validation` and an explicit provenance reason
(`hook-capture`, `unattributed`, `imported`, `recovered`, or `revived`). Confirm
one or more items atomically with `brot object validate <obj>` (multi-ID
supported; add `--keep` to pin). Creation-proving hook Git artifacts (worktrees
and branches) can auto-qualify in `brot status`/`brot sweep`/`brot object clean`
only when end-of-life is positively proven (exact merged PR or verified local
merge past `creation_sha`), disposal authority holds, all checks pass at `low`
risk, and the effect is reversible. `unattributed`, `imported`, `recovered`,
`revived`, and all hook-captured `file`/`directory` items always require manual
validation (no `/tmp` exemption). Zero-deletion reconciliations (merged/closed
PRs, confirmed-absent items, already-deleted remote branches) auto-reconcile
without validation. In `brot blocker list` (JSON `needs_validation[]`), identify
them by `kind: "needs-validation"` rather than display wording:

| Label | Origin |
|---|---|
| `auto-detected; verify before cleanup` | registered by a hook |
| `registered outside any session; verify before cleanup` | unattributed registration |
| `imported; verify before cleanup` | from `brot db import --file <path>` |
| `needs validation; verify before cleanup` | recheck (e.g., a worktree that reappeared) |

## Registering by hand

Register anything hooks missed (directories, cloud resources, custom items,
files written by tools hooks do not observe):

```sh
brot object register --type worktree ../repo-topic
brot object register --type branch feat/topic --repo .
brot object register --type branch feat/topic --repo . --remote origin
brot object register --type pr https://github.com/owner/repo/pull/1
brot object register --type file ./scratch/out.json --note "probe output"
```

- Registration is idempotent: registering the same locator twice adds another
  registration to the same object record.
- Registering a path before creating it is valid; `brot` prints a stderr warning
  and sets `"missing_on_disk": true` in JSON (`-q` silences the warning).
- Attach blockers at registration time with `--blocked-by-pr <url>`,
  `--blocked-by-path <path>`, or `--blocked-by-object <obj>`.
- Pass `--on-behalf-of user` only when the user explicitly asked for that action
  in this session.

## Inspecting status

```sh
brot session current -o json
brot status -o json
brot status --details
brot status --explain <obj>
brot session report -o json
brot object list
brot object list --all -o json
brot object view <obj>
brot session list
brot session view <ses>
brot config view --show-origin -o json
```

Pass `--json` (or `-o json`) whenever reading fields programmatically. If a
non-TTY call has no session attribution, `brot object list`, `brot blocker list`,
and `brot doctor` return explicit `unresolved-attribution` instead of widening
to all objects on the machine (pass `--session <id>` or `--all`, or run
`brot session current -o json` to diagnose attribution).

## Linking sessions

Session links are human-only from a terminal. When continuing from an earlier
session, give the user the command to run (check exact flags with
`brot session link --help`):

```sh
brot session link <src-ses> --continues <dst-ses>
```

## See also

- `brot skill view blockers -o table` — recording and resolving blockers
- `brot skill view cloud -o table` — registering cloud resources with delete/check commands
- `brot skill view degraded-modes -o table` — checking whether hooks are running
- `brot object register --help` — full flag reference
