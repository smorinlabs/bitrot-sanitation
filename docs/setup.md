# Setup Guide

`brot` is modular: you always install the **`brot` CLI**, and then choose how deeply to connect it to your coding agents—**hooks + skill**, **hooks only**, **skill only**, or **CLI only**.

The agent workflow guide ships directly inside the `brot` binary (`brot skill view` and `brot skill list`), so upgrading `brot` automatically keeps agent instructions in sync. You can connect your harnesses either via **one-command CLI setup** (`brot skill install` — writes thin `SKILL.md` stubs and direct JSON/JS hooks where no plugin or discovered non-plugin hook already covers that harness, leaving Muse hooks to Muse's native plugin manager, Borg One hooks to `~/.borg1/config.toml`, Pi extensions to `pi install` / `~/.pi/agent/extensions/`, and DeepSeek Harness Cordis plugins to `dsh plugin` / `~/.dsh/cordis.patch.yml`) or via the **companion plugin marketplace** ([`smorinlabs/bitrot-sanitation-skill`](https://github.com/smorinlabs/bitrot-sanitation-skill)). `brot doctor` and `brot hook` remain strictly read-only on harness config files; `brot skill install` skips detected user/project plugins and symlinked Mode C stubs, refuses conflicts (`BROT503`) on foreign `SKILL.md` files, foreign OpenCode `brot.js`, or foreign Antigravity `"brot"` groups unless `--force` is passed, and always preserves customized Claude Code / Codex hooks even with `--force`; `brot skill uninstall` removes CLI-owned stubs and exact canonical hook handlers (preview with `--dry-run` before switching modes).

### Quick CLI setup (`brot skill install`)

```sh
brot skill status                        # inspect plugin vs. direct skill and hook status
brot skill install --dry-run             # preview changes without writing anything
brot skill install --print               # print canonical stub + hook config to stdout without writing files
brot skill install                       # install thin skill stubs + direct hooks (skips plugin-managed harnesses)
brot skill install --harness opencode    # target a single harness
brot skill install --skill-only          # install thin skill stubs only (no hooks)
brot skill uninstall                     # remove CLI-owned stubs and exact CLI-owned hooks (leaves plugins/symlinks untouched)
```

Direct installs record per-entry SHA-256 receipts under `$XDG_STATE_HOME/brot/install-receipts/` so future `brot skill install` upgrades replace unmodified CLI-installed stubs cleanly without `--force`, while preserving any hand-edited or plugin-owned file.

Agents with only the CLI installed can read the same progressive-disclosure guide directly:

```sh
brot skill view                      # 100% pure static Layer 1 overview
brot skill list                      # list Layer 2 topic slugs
brot skill view cleanup              # drill into one static topic module
brot session current -o json         # live read-only whoami: identity, policy, DB, and hook status
brot session report -o json          # single-call read-only end-of-session report
```

---

## Step 1: Install the `brot` CLI

### Prerequisites

- **Rust 1.96+** (to build from source)
- **Git 2.45.0+** (required for cleaning git worktrees and branches)
- **`gh` CLI** (optional; used for PR blocker checks and closing PRs)

### Install

```sh
# From a local checkout of bitrot-sanitation
cargo install --path . --locked

# Or directly from GitHub
cargo install --git https://github.com/smorinlabs/bitrot-sanitation.git --locked
```

Confirm the binary is on `PATH` and inspect its capabilities:

```sh
brot --version -o json
```

Initialize the local database **before starting your first agent session**. Hooks never create or migrate `brot.db`. Until the database is ready, automatic tracking and the pre-tool delete guard are inactive. Run the same command after an upgrade to apply any schema migration.

```sh
brot doctor --fix
```

---

## Step 2: Choose an Integration Mode

| Mode | Auto-capture & reminders | Pre-tool raw-delete guard | Agent skill discipline | Consent / approval |
|---|---|---|---|---|
| **[A. Hooks + Skill (Recommended)](#mode-a-hooks-and-skill-recommended)** | Yes (Antigravity: session-start only; no `post-compact` or subagent hooks) | Yes (when `[guard]` enabled) | Yes | Per harness (Codex `/hooks`, Muse `approve`) |
| **[B. Hooks only](#mode-b-hooks-only-no-skill)** | Yes (Antigravity: session-start only; no `post-compact` or subagent hooks) | Yes (when `[guard]` enabled) | No | Per harness (Codex `/hooks`, Muse `approve`) |
| **[C. Skill only](#mode-c-skill-only-no-hooks)** | No (explicit registration) | No | Yes | None |
| **[D. CLI only](#mode-d-cli-only)** | No | No | No | None |

---

## Mode A: Hooks and Skill (Recommended)

Install the `brot` plugin from [`smorinlabs/bitrot-sanitation-skill`](https://github.com/smorinlabs/bitrot-sanitation-skill). Each plugin ships both the thin hooks (`brot hook <harness> <event>`) and the `brot` skill.

### Claude Code

```sh
claude plugin marketplace add smorinlabs/bitrot-sanitation-skill
claude plugin install brot@bitrot-sanitation-skill
```

### Codex

```sh
codex plugin marketplace add smorinlabs/bitrot-sanitation-skill
codex plugin add brot@bitrot-sanitation-skill
```

Then open `/hooks` in Codex and trust the `brot` hooks. (Upgrading the `brot` binary alone requires no re-trust; upgrading the plugin bundle requires re-trusting in `/hooks`.)

### Muse

```sh
muse plugins marketplace add bitrot-sanitation-skill https://github.com/smorinlabs/bitrot-sanitation-skill.git
muse plugins install brot@bitrot-sanitation-skill
muse plugins approve brot
```

### OpenCode

Install the packaged `brot-opencode` plugin directly with `opencode plugin add` (OpenCode v2.5.1+), and link the `brot` skill (OpenCode v2.5.1 discovers both `~/.agents/skills/brot` and `~/.config/opencode/skills/brot`):

```sh
opencode plugin add 'github:smorinlabs/bitrot-sanitation-skill#main::path:plugins/brot/opencode'

git clone https://github.com/smorinlabs/bitrot-sanitation-skill.git
mkdir -p ~/.config/opencode/skills
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/skills/brot" ~/.config/opencode/skills/brot
```

Or, for a local checkout of `bitrot-sanitation-skill`, link the plugin package directory instead of using `opencode plugin add`:

```sh
mkdir -p ~/.config/opencode/plugins ~/.config/opencode/skills
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/opencode" ~/.config/opencode/plugins/brot
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/skills/brot" ~/.config/opencode/skills/brot
```

### Antigravity

```sh
git clone https://github.com/smorinlabs/bitrot-sanitation-skill.git
agy plugin install ./bitrot-sanitation-skill/plugins/brot
```

### Borg One (`borg1`)

Link the `brot` skill into `~/.borg1/skills` (or `~/.agents/skills`) and add the `[[hooks.*]]` block from [Mode B → Borg One](#borg-one-borg1-1) to `~/.borg1/config.toml`:

```sh
git clone https://github.com/smorinlabs/bitrot-sanitation-skill.git
mkdir -p ~/.borg1/skills
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/skills/brot" ~/.borg1/skills/brot
```

### Pi

```sh
git clone https://github.com/smorinlabs/bitrot-sanitation-skill.git
mkdir -p ~/.pi/agent/extensions ~/.pi/agent/skills
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/pi/brot.ts" ~/.pi/agent/extensions/brot.ts
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/skills/brot" ~/.pi/agent/skills/brot
```

(Or install the Pi package directly with `pi install "$PWD/bitrot-sanitation-skill/plugins/brot"`.)

### DeepSeek Harness (`dsh`)

Install the Cordis plugin globally across all profiles (via `${DSH_HOME:-~/.dsh}/cordis.patch.yml`, or into one profile with `dsh plugin --profile <name> add ./bitrot-sanitation-skill/plugins/brot/deepseek-harness`) and symlink the skill into `${DSH_HOME:-~/.dsh}/skills/brot` (or `~/.agents/skills/brot`):

```sh
git clone https://github.com/smorinlabs/bitrot-sanitation-skill.git
DSH_HOME_DIR="${DSH_HOME:-$HOME/.dsh}"
mkdir -p "$DSH_HOME_DIR/skills"
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/skills/brot" "$DSH_HOME_DIR/skills/brot"
```

Then add this entry to `"$DSH_HOME_DIR/cordis.patch.yml"` (default `~/.dsh/cordis.patch.yml`, creating it if absent; if it already contains a list, append the `- insert:` block):

```yaml
- insert:
    - id: brot
      name: /absolute/path/to/bitrot-sanitation-skill/plugins/brot/deepseek-harness/brot.mjs
```

See [`bitrot-sanitation-skill`'s README](https://github.com/smorinlabs/bitrot-sanitation-skill#readme) for harness-specific upgrade and uninstall commands.

---

## Mode B: Hooks Only (No Skill)

Use this mode if you want automatic object tracking, session-start reminders, optional `[guard]` raw-delete interception—and, on Claude Code, Codex, Muse, OpenCode, Borg One, Pi, and DeepSeek Harness, post-compaction reminders (plus subagent lineage on harnesses with built-in subagents; Antigravity does not expose `PostCompact` or dedicated subagent hook events)—without loading the `brot` skill into your agent's instructions.

Every hook command below uses the exact form recognized by `brot doctor` and fails open (exits `0`) if `brot` is missing from `PATH`. See [`hook-contract.md`](hook-contract.md) for the complete event and payload contract.

### Claude Code

Merge this `hooks` block into `~/.claude/settings.json` (or `$CLAUDE_CONFIG_DIR/settings.json`):

```json
{
  "hooks": {
    "SessionStart": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook claude-code session-start; fi"
          }
        ]
      }
    ],
    "SessionEnd": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook claude-code session-end; fi"
          }
        ]
      }
    ],
    "PreToolUse": [
      {
        "matcher": "Bash|ExitWorktree",
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook claude-code pre-tool; fi"
          }
        ]
      }
    ],
    "PostToolUse": [
      {
        "matcher": "Bash|Write|EnterWorktree|ExitWorktree",
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook claude-code post-tool-use; fi"
          }
        ]
      }
    ],
    "PostToolUseFailure": [
      {
        "matcher": "Bash|Write|EnterWorktree|ExitWorktree",
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook claude-code post-tool-use-failure; fi"
          }
        ]
      }
    ],
    "SubagentStart": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook claude-code subagent-start; fi"
          }
        ]
      }
    ],
    "SubagentStop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook claude-code subagent-stop; fi"
          }
        ]
      }
    ],
    "PostCompact": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook claude-code post-compact; fi"
          }
        ]
      }
    ]
  }
}
```

### Codex

Merge this `hooks` block into `~/.codex/hooks.json` (or `$CODEX_HOME/hooks.json`), then open `/hooks` in Codex to trust each hook:

```json
{
  "hooks": {
    "SessionStart": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook codex session-start; fi"
          }
        ]
      }
    ],
    "SessionEnd": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook codex session-end; fi"
          }
        ]
      }
    ],
    "PreToolUse": [
      {
        "matcher": "Bash|apply_patch|mcp__codex_apps__github_update_pull_request",
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook codex pre-tool; fi"
          }
        ]
      }
    ],
    "PostToolUse": [
      {
        "matcher": "Bash|apply_patch|mcp__codex_apps__github_create_pull_request|mcp__codex_apps__github_update_pull_request",
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook codex post-tool-use; fi"
          }
        ]
      }
    ],
    "SubagentStart": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook codex subagent-start; fi"
          }
        ]
      }
    ],
    "SubagentStop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook codex subagent-stop; fi"
          }
        ]
      }
    ],
    "PostCompact": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook codex post-compact; fi"
          }
        ]
      }
    ]
  }
}
```

### OpenCode

OpenCode separates plugin modules from skills naturally. Install only the plugin (skip linking `skills/brot`):

```sh
opencode plugin add 'github:smorinlabs/bitrot-sanitation-skill#main::path:plugins/brot/opencode'
```

Or link the plugin package directory from a local checkout:

```sh
git clone https://github.com/smorinlabs/bitrot-sanitation-skill.git
mkdir -p ~/.config/opencode/plugins
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/opencode" ~/.config/opencode/plugins/brot
```

### Pi

Pi separates extension modules from skills. Link only `brot.ts` into `~/.pi/agent/extensions/` (skip the `skills/brot` symlink):

```sh
git clone https://github.com/smorinlabs/bitrot-sanitation-skill.git
mkdir -p ~/.pi/agent/extensions
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/pi/brot.ts" ~/.pi/agent/extensions/brot.ts
```

### Antigravity

Merge this `"brot"` hook group into `~/.gemini/config/hooks.json` (global) or `<repo>/.agents/hooks.json` (workspace). The `else printf '{}\n'` fallback satisfies Antigravity's JSON stdout contract when `brot` is absent:

```json
{
  "brot": {
    "SessionStart": [
      {
        "type": "command",
        "command": "if command -v brot >/dev/null 2>&1; then brot hook antigravity session-start; else printf '{}\\n'; fi"
      }
    ],
    "PreToolUse": [
      {
        "matcher": "run_command",
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook antigravity pre-tool; else printf '{}\\n'; fi"
          }
        ]
      }
    ],
    "PostToolUse": [
      {
        "matcher": "run_command|write_file|write_to_file",
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook antigravity post-tool-use; else printf '{}\\n'; fi"
          }
        ]
      }
    ],
    "Stop": [
      {
        "type": "command",
        "command": "if command -v brot >/dev/null 2>&1; then brot hook antigravity stop; else printf '{}\\n'; fi"
      }
    ]
  }
}
```

### Muse

Muse loads verified hooks through native plugin manifests (`.muse-plugin/plugin.json`). To install hooks without the skill, create a local plugin directory containing only `.muse-plugin/plugin.json` with `capabilities.hooks` (copied from `plugins/brot/.muse-plugin/plugin.json` in `bitrot-sanitation-skill`, omitting `capabilities.skills`), then install and approve it:

```sh
muse plugins install ./path/to/brot-hooks-only
muse plugins approve brot
```

### Borg One (`borg1`)

Add these hook entries to `~/.borg1/config.toml` (global, always loaded) or `<repo>/.borg1/config.toml` (project-scoped; run `borg1 trust allow` in the repository so it is trusted in `~/.borg1/trust.toml`). Every hook must set `format = "claude"` because Borg One defaults to `"simple"`, and `SessionEnd` uses `matcher = "*"` so child subagent completions (`subagent_complete`) also fire:

```toml
[[hooks.SessionStart]]
format = "claude"
command = "if command -v brot >/dev/null 2>&1; then brot hook borg1 session-start; fi"

[[hooks.SessionEnd]]
matcher = "*"
format = "claude"
command = "if command -v brot >/dev/null 2>&1; then brot hook borg1 session-end; fi"

[[hooks.PreToolUse]]
matcher = "Bash|Monitor"
format = "claude"
command = "if command -v brot >/dev/null 2>&1; then brot hook borg1 pre-tool; fi"

[[hooks.PostToolUse]]
matcher = "Bash|Write"
format = "claude"
command = "if command -v brot >/dev/null 2>&1; then brot hook borg1 post-tool-use; fi"
```

### DeepSeek Harness (`dsh`)

DeepSeek Harness separates Cordis plugins from skills naturally. Add only the plugin entry in `${DSH_HOME:-~/.dsh}/cordis.patch.yml` (or run `dsh plugin --profile <name> add ./bitrot-sanitation-skill/plugins/brot/deepseek-harness`) and skip the `${DSH_HOME:-~/.dsh}/skills/brot` symlink:

```yaml
- insert:
    - id: brot
      name: /absolute/path/to/bitrot-sanitation-skill/plugins/brot/deepseek-harness/brot.mjs
```

> **Tip:** In hooks-only mode, hook-registered objects start with `needs_validation` because hooks carry lower trust than explicit calls. Run `brot object validate <id>` before cleaning them, or `brot object validate <id> --keep` to pin an object you want to retain (pinned objects are refused by `brot object clean`).

---

## Mode C: Skill Only (No Hooks)

Use this mode if hooks are disabled in your environment, you want zero hook approval steps, or you are using an agent harness without a `brot` hook adapter.

Clone [`smorinlabs/bitrot-sanitation-skill`](https://github.com/smorinlabs/bitrot-sanitation-skill) and symlink (or copy) **only** the `skills/brot` directory into your agent's skills directory:

```sh
git clone https://github.com/smorinlabs/bitrot-sanitation-skill.git

# Shared agent skills directory (Antigravity, Codex, OpenCode v2.5.1+, Pi, DeepSeek Harness, and tools reading ~/.agents/skills)
mkdir -p ~/.agents/skills
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/skills/brot" ~/.agents/skills/brot

# DeepSeek Harness (dsh-specific skills directory)
DSH_HOME_DIR="${DSH_HOME:-$HOME/.dsh}"
mkdir -p "$DSH_HOME_DIR/skills"
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/skills/brot" "$DSH_HOME_DIR/skills/brot"

# Claude Code
mkdir -p ~/.claude/skills
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/skills/brot" ~/.claude/skills/brot

# OpenCode (alternative OpenCode-specific skills directory)
mkdir -p ~/.config/opencode/skills
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/skills/brot" ~/.config/opencode/skills/brot

# Borg One
mkdir -p ~/.borg1/skills
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/skills/brot" ~/.borg1/skills/brot
```

What changes without hooks:
- Agents register objects explicitly via `brot object register` instead of relying on automatic capture.
- Session-start / post-compaction context injection and the `[guard]` pre-tool raw-delete guard do not run.
- Run `brot doctor --discover` periodically to spot unregistered worktrees or branches in repos where `brot` tracks objects.

---

## Mode D: CLI Only

Install just the `brot` binary from [Step 1](#step-1-install-the-brot-cli). When run interactively from a terminal with no harness session variable set, `brot` records actions as `human` trust and scopes queries (`object list`, `blocker list`, `doctor`) to all objects on the machine.

---

## Step 3: Verify Your Setup

If you installed hooks, start a new session in your agent. In any mode, run the health check from your terminal.

```sh
brot doctor
```

Check the report for your setup.

- **Database.** If `brot doctor` reports a missing database or a pending migration, run `brot doctor --fix` and restart the agent session.
- **Hooks (modes A and B).** Check your agent's declaration, consent, and latest event. The counts cover the last 24 hours. Check `$XDG_STATE_HOME/brot/hook.log` for errors.
- **Attribution.** This section summarizes explicit registrations across the machine over the last seven days. A hook can fire with `no explicit registrations`. An earlier registration can produce `working` even if the current shell has lost its session ID.

### Check the current agent shell

For modes A, B, and C, ask the agent to run this block in **one shell command**. Omit `--session` and leave the shell's session variables unchanged so you can test what the agent passes to `brot`.

The check uses `uuidgen` to give each run a unique name. It registers a disposable `custom` object, shows its registration, and marks it cleaned. No file or cloud resource is created.

```sh
probe_name=$(uuidgen) &&
probe_id=$(brot object register -o name --type custom \
  --subtype setup-check "$probe_name") &&
brot object view "$probe_id" &&
brot object mark-cleaned "$probe_id" &&
brot session list
```

Under `registrations:`, find the `agent` row and its `brot` session ID, such as `ses_7`. Find the same ID in `brot session list`. The next two columns must match the harness and session ID of the conversation that ran the command. For example, in Codex, expect `codex` and the current thread ID. The `[not verifiable]` message is expected for a custom object.

If the registration has no session ID or points to another session, check which variable reaches the agent's shell. `BROT_SESSION` takes precedence over the agent's own variable, such as `CLAUDE_CODE_SESSION_ID` or `CODEX_THREAD_ID` ([design §10.2](design.md) lists all 18). Do not export `BROT_SESSION` in a shell that starts agents: every agent started there would be credited to that session.

### Check configuration

Inspect the merged settings and check for invalid project overrides (`BROT203`).

```sh
brot config view --show-origin
brot config validate
```
