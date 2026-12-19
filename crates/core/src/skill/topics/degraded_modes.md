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
outdated schema after an upgrade), tell the user to run report-only `brot doctor`
first and then:

```sh
brot doctor --fix
```

## Checking whether hooks and skill integration are active

Hooks fail silently when a plugin is disabled, Codex hooks are untrusted, Muse
hooks are unapproved, Antigravity hooks are disabled, OpenCode disables the
plugin (`-brot`/`-brot-opencode` in `opencode.json[c]`), Borg One hooks are
missing from `~/.borg1/config.toml` or project repo lacks trust, Pi extension
is disabled or project untrusted, DeepSeek Harness Cordis plugin is missing or
`disabled: true` in `cordis.patch.yml`, or `brot.db` is missing.

1. **Start check:** Run `brot session view <ses> -o json` (e.g.
   `claude-code:$CLAUDE_CODE_SESSION_ID`, `borg1:$BORG1_SESSION_ID`,
   `pi:$PI_SESSION_ID`, `deepseek-harness:$DSH_SESSION_ID`) and inspect
   `session.start_source`. A missing session,
   absent `start_source`, or `start_source: "unknown"` (which can occur either
   when created via an explicit command or when a start hook carried an
   unrecognized source) cannot establish that the start hook fired — treat
   start-hook activity as **unverified** and inspect `brot doctor` before
   concluding hooks are inactive.
2. **Tool capture check:** After a capturable command (such as
   `git worktree add`), inspect `brot object view <obj> -o json` and confirm
   `object.registration_list[]` includes an entry with `source: "hook"` whose
   `session` matches the current session ID (not merely an older or manual
   registration; `object.registrations` is only the integer count).
3. **Diagnose installation, hooks, and attribution:**
   ```sh
   brot skill status
   brot doctor
   brot config validate -o json
   ```
   `brot doctor` reports per-harness declarations, consent/enablement, last
   event seen, recent errors, and a read-only `reconcile` summary. Note that
   `brot doctor`'s `attribution` section is **machine-wide over the last 7 days**,
   so confirm live shell attribution with a disposable `custom` probe
   (`brot object register -o name --type custom --subtype setup-check <name>`
   followed by `brot object view <obj>` and `brot object mark-cleaned <obj>`)
   before relying on session-scoped `brot object list`.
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
