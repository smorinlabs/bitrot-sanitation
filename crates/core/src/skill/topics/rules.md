# Hook capture, close, guard, and parse rules

`brot` ships a central registry of built-in rules (`C*` auto-capture, `X*`
auto-close capture, `G*` pre-tool raw-delete guard, `P*` shell parsing) plus
optional user-defined custom rules (`UC*`, `UX*`, `UG*`) configured in
`brot_config.toml`.

## Inspecting active rules

Do not guess whether a command will be auto-captured, auto-closed, or blocked by
`[guard]`. Query the live registry directly:

```sh
brot rule list
brot rule list --family close
brot rule list --family guard --show-origin
brot rule view G101
brot rule explain "rm -rf ./tmp/scratch"
brot rule explain --phase close "git worktree remove ../wt"
```

- `brot rule list` shows every built-in and custom rule with its effective state
  (`on`, `hint`, `off`, `block`, `warn`, `ignore`) and harness support. Filter
  with `--family` (`capture`, `close`, `guard`, `parse`), `--source`,
  `--harness`, or `--state`.
- `brot rule view <id>` shows full matching criteria, exclusions, verification
  steps, and per-harness wire-protocol support.
- `brot rule explain "<cmd>"` evaluates a shell command against capture, close,
  and guard rules under the active config without mutating anything (pass
  `--phase capture`, `--phase close`, or `--phase guard` to narrow).

## Guard and close policy rules

- `[guard] enabled = false` globally disables pre-tool interception; `[guard] mode`
  sets `"off"` (default), `"warn"`, or `"block"`. Project config may tighten
  `[guard] mode` (`off` → `warn` → `block`) but never weaken it (`BROT203`).
- `[close]` (`enabled = true` default) is user/system-only (`BROT203` if set in
  project config) and runs non-blockingly on `PostToolUse`.
- If the pre-tool guard blocks a raw delete, do not work around it with another
  raw shell command — clean the tracked object through `brot object clean <obj>`.

## See also

- `brot skill view cleanup -o table` — safe cleanup, `[close]`, and `brot reconcile`
- `brot skill view degraded-modes -o table` — verifying hooks are active
- `brot rule --help` — full flag reference
