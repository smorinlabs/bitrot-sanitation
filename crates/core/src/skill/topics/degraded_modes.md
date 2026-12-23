# Degraded modes and hook diagnostics

## `brot` is not installed

If `command -v brot` fails, hooks no-op by design. Tell the user `brot` is
missing, share the install command below, and stop registering. Do not maintain
a substitute registry in notes or files.

```sh
cargo install --git https://github.com/smorinlabs/bitrot-sanitation.git --locked
```

## No `brot` database yet (or schema behind)

Hooks (including the pre-tool raw-delete guard) and all read commands never
create or migrate `brot.db`. If `brot session current -o json` reports
`database.status: "missing"`, or a read command exits `5` (`BROT501`) on a
behind schema, tell the user to initialize or migrate:

```sh
brot db init
brot doctor --fix
```

## Checking attribution, config, DB, and hooks (zero probes)

Hooks fail silently when a plugin is disabled, Codex hooks are untrusted, Muse
hooks are unapproved, Antigravity hooks are disabled, OpenCode disables the
plugin (`-brot`/`-brot-opencode` in `opencode.json[c]`), Borg One hooks are
missing from `~/.borg1/config.toml` or project repo lacks trust, Pi extension
is disabled or project untrusted, DeepSeek Harness Cordis plugin is missing or
`disabled: true` in `cordis.patch.yml`, or `brot.db` is missing.

1. **Zero-probe whoami check:** Run `brot session current -o json` first (zero
   DB writes, zero external subprocesses, zero disposable probe objects):
   ```sh
   brot session current -o json
   ```
   Inspect:
   - `caller.attributed` (`false` means no session env var and no TTY — scoped
     `object list`, `blocker list`, and `doctor` will return explicit
     `unresolved-attribution` instead of widening globally);
   - `session.registered` and `session.start_hook_verified` (`false` when
     missing or `start_source: "unknown"`, meaning start-hook activity is
     unverified);
   - `database.status` (`ready`, `missing`, `unreadable`) and `config.status`
     (`ok`, `invalid`);
   - `integration` (lazy single-harness declaration, consent/trust, disabled
     state, and exact remediation advice for the active harness).
2. **Tool capture check:** After a capturable command (such as
   `git worktree add`), inspect `brot object view <obj> -o json` and confirm
   `object.registration_list[]` includes an entry with `source: "hook"` whose
   `session` matches `session.id` from `brot session current -o json` (not
   merely an older or manual registration; `object.registrations` is only the
   integer count).
3. **Full machine diagnostics when needed:**
   ```sh
   brot skill status
   brot doctor --all
   brot config validate -o json
   ```
   `brot doctor` reports machine-wide per-harness declarations, consent, last
   event seen, recent errors, 7-day attribution stats, and a read-only
   `reconcile` summary.
4. **Report once per cause per session** in priority order: `brot` missing →
   version/capabilities out of range → DB missing/outdated → plugin/hooks not
   installed or disabled (Antigravity `agy plugin enable brot`; OpenCode remove
   `"-brot"`/`"-brot-opencode"` from `opencode.json[c]`; Borg One merge
   `hooks/borg1-hooks.toml` into `~/.borg1/config.toml` or `borg1 trust allow`;
   DeepSeek Harness add to `~/.dsh/cordis.patch.yml` without `disabled: true`
   or `dsh plugin --profile <name> add`) → Codex `/hooks` untrusted → Muse
   `muse plugins approve brot` needed → Pi project folder untrusted.
5. **Keep working:** Register missed objects manually
   (`brot skill view registration -o table`) so the registry stays complete.

## A `brot` command fails while registering

Registration fails open. Continue the user's task and report the failed command
and error clearly.

## See also

- `brot skill view registration -o table` — manual registration workflow
- `brot skill view rules -o table` — inspecting why a hook rule did or did not fire
- `brot doctor --help` — full doctor options
