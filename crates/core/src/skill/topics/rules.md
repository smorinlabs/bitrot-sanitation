# Hook capture, guard, and parse rules

`brot` ships a central registry of built-in rules (`C*` auto-capture, `G*`
pre-tool raw-delete guard, `P*` shell parsing) plus optional user-defined custom
rules (`UC*`, `UG*`) configured in `brot_config.toml`.

## Inspecting active rules

Do not guess whether a command will be auto-captured or blocked by `[guard]`.
Query the live registry directly:

```sh
brot rule list
brot rule list --family guard --show-origin
brot rule view G101
brot rule explain "rm -rf ./tmp/scratch"
```

- `brot rule list` shows every built-in and custom rule with its effective state
  (`on`, `hint`, `off`, `block`, `warn`, `ignore`) and harness support. Filter
  with `--family`, `--source`, `--harness`, or `--state`.
- `brot rule view <id>` shows full matching criteria, exclusions, verification
  steps, and per-harness wire-protocol support.
- `brot rule explain "<cmd>"` evaluates a shell command against capture and guard
  rules under the active config without mutating anything (pass `--phase capture`
  or `--phase guard` to narrow).

## Guard policy rules

- `[guard] enabled = false` globally disables pre-tool interception; `[guard] mode`
  sets `"off"` (default), `"warn"`, or `"block"`.
- Project config (`.brot/brot_config.toml`) may tighten `[guard] mode`
  (`off` → `warn` → `block`) but never weaken it (`BROT203`).
- If the pre-tool guard blocks a raw delete, do not work around it with another
  raw shell command — clean the tracked object through `brot object clean <obj>`.

## See also

- `brot skill view cleanup` — safe cleanup sequence and `[clean] policy`
- `brot skill view degraded-modes` — verifying hooks are active
- `brot rule --help` — full flag reference
