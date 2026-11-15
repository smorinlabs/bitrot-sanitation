# bitrot-sanitation
brot: a per-machine cleanup registry and safe-delete CLI for coding-agent sessions (Rust + SQLite)

## Cleaning

From v0.5.0, `brot` deletes what it has registered, after its checks pass:

```bash
brot object clean <id>… --dry-run     # print the plan and every refusal; change nothing
brot object clean <id>…               # file, directory, worktree, local branch, PR
brot object restore <id>              # move a quarantined item back
brot quarantine list                  # held items and the area each is in
brot quarantine purge [<id>…]         # delete held items past retention, or the named ones now
brot doctor --fix                     # recover a clean that was interrupted
```

A file or directory is quarantined by default (`--mode quarantine|trash|hard`). A worktree is removed with `git worktree remove`, and a local branch is deleted, each after a backup ref `refs/brot/backup/<id>/<k>` is written. For a remote branch, `brot` prints the push command and runs nothing. At a terminal `brot` asks before it deletes; `--yes` gives consent without a prompt. The full rules are in `docs/design.md` §9.

Platform notes:
- Cleaning a worktree or a branch needs git 2.45.0 or newer.
- `--mode trash` works on macOS only.
- An item on another volume than the database is quarantined beside itself, in `<parent>/.brot-quarantine-<uid>/`, and stays there.
