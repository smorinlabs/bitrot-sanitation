# Degraded modes and hook diagnostics

## `brot` is not installed

If `command -v brot` fails, hooks no-op by design. Tell the user `brot` is
missing, share the install command below, and stop registering. Do not maintain
a substitute registry in notes or files.

```sh
cargo install --git https://github.com/smorinlabs/bitrot-sanitation.git --locked
```

## No `brot` database yet

Hooks (including the pre-tool raw-delete guard) never create or migrate
`brot.db`. If `brot skill view` or `brot doctor` reports no database yet (or an
outdated schema after an upgrade), tell the user to run:

```sh
brot doctor --fix
```

## Checking whether hooks and skill integration are active

Hooks fail silently when a plugin is disabled, Codex hooks are untrusted, Muse
hooks are unapproved, Antigravity hooks are disabled, or `brot.db` is missing.

1. **Check installation and hooks:**
   ```sh
   brot skill status
   brot doctor
   ```
   `brot skill status` reports per-harness skill and hook state (`plugin`,
   `current`, `outdated`, `missing`, `foreign`, `duplicate`,
   `manual-plugin-required`). `brot doctor` reports hook declarations, trust or
   approval state, last event seen, recent hook errors, and session attribution.
2. **Check config errors:** If `BROT203` or config warnings appear, run
   `brot config validate -o json` to find invalid project overrides (loosening
   `[clean] policy`, weakening `[guard] mode`, or setting `hard` delete mode).
3. **Check session and tool capture:** Run `brot session view <ses>` and, after
   creating a tracked artifact, verify `brot object list -o json` shows it.
4. **Report once per cause per session** in priority order: `brot` missing → DB
   missing/outdated → plugin/hooks not installed or disabled → Codex `/hooks`
   untrusted → Muse `muse plugins approve brot` needed.
5. **Keep working:** Register missed objects manually (`brot skill view registration`)
   so the registry stays complete.

## A `brot` command fails while registering

Registration fails open. Continue the user's task and report the failed command
and error clearly.

## See also

- `brot skill view registration` — manual registration workflow
- `brot skill view rules` — inspecting why a hook rule did or did not fire
- `brot doctor --help` — full doctor options
