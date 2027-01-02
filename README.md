# bitrot-sanitation (`brot`)

**A per-machine cleanup registry and safe-delete CLI for coding-agent sessions.**

Single Rust binary · Bundled SQLite · Zero `unsafe` · Works with **Claude Code**, **Codex**, **Muse**, **OpenCode**, **Antigravity**, **Borg One**, **Pi**, and **DeepSeek Harness**

[Why](#why-brot) · [Hooks vs. Skill](#how-hooks-and-the-skill-work-together) · [See It Work](#see-it-work) · [Features](#what-brot-tracks-and-cleans) · [Setup Modes](#choose-your-setup) · [Install](#installation) · [Usage](#common-usage) · [Safety](#why-you-can-trust-it) · [Config](#configuration) · [Docs](#documentation)

---

## Why `brot`?

Coding agents constantly spin up git worktrees, feature branches, draft PRs, scratch files outside repos, and temporary cloud resources. When a session crashes, compacts, or runs `/clear`, that context disappears—leaving you choosing between lingering debris ("bitrot"), burning tokens to rediscover what is safe to delete, or running raw `rm -rf` / `git branch -D` and wiping out unpushed work.

`brot` solves this with a durable local SQLite registry, machine-checked blockers, and deterministic pre-delete safety checks—with reversible soft-delete modes when it cleans up:

```text
Coding Agents (Hooks · Skill · Manual CLI)
        │
        ▼
  brot CLI + SQLite (sessions, objects, blockers, trust, audit log)
        │
        ▼
  Safety Gate (fresh checks · blockers · policy · effective deny list)
        │
        ▼
  Reversible Soft-Delete (quarantine · archive · backup-ref · PR close) ◄──► restore
```

---

## How Hooks and the Skill Work Together

`brot` splits agent integration into two deliberate layers—**deterministic hooks** (background plumbing) and the **`brot` Agent Skill** (agent judgment)—so you can install both together or use either one alone.

### What the hooks do (and why they exist)

Hooks (`brot hook <harness> <event>` across Claude Code, Codex, Muse, OpenCode, and Antigravity) are thin, deterministic, zero-token callbacks wired into your harness. Their purpose is to handle the mechanical tracking, continuity, and guardrails that agents forget under context pressure:

1. **Auto-capture (`capture.*` / `C101`–`C401`):** Watch completed tool calls (`PostToolUse` / `tool.execute.after`) and automatically register newly created git worktrees (including Claude Code `EnterWorktree` `C108`), local branches, pull requests (`gh pr create` `C201`, REST `gh api` `C202`, Codex MCP `C203`), and out-of-repo files (`C301` on Claude Code, Codex `apply_patch`, OpenCode pre-stat, and Antigravity; plus opt-in remote branches `C106`, `git`/`gh repo` clones `C107`, and shell-created files/dirs `C302`) in SQLite as `needs_validation`—normalized by `[recognize.parse]` (`P101`–`P107`).
2. **Post-tool auto-close (`close.*` / `X101`–`X305`, enabled by default):** When an agent deletes, prunes, closes, or merges an already-tracked object directly (independent of `[guard]`, so you can run non-blocking `[guard] mode = "off"` while still keeping the registry accurate), `brot` records the item as `cleaned` with explicit provenance (`clean-hook`, matched `X###`/`UX###` code, `close_verified = verified|unverified`) and bypass eval telemetry (`close_prior_status`, `close_bypass = true` when `keep`, open blockers, `cleaning`, or tampered `quarantined` artifacts were bypassed). Local targets are verified absent on disk/git (`verified`); remote/PR closes stay zero-network (`unverified`, with a Codex error-output guard).
3. **Pre-tool auto-guard (`guard.*` / `G101`–`G306`, opt-in):** Inspect destructive shell and native tool calls *before* they execute (`PreToolUse` / `tool.execute.before`) and warn or block when a raw delete (`rm`, `trash`, `find -delete`/`-exec rm`, inline Python/Node deletes `G305`, Codex `apply_patch` deletes `G306`, `git worktree remove/prune`, Claude `ExitWorktree` `G106`, `git branch -d/-D`, `git update-ref -d` `G105`, `git push --delete`, `gh pr close`, `gh pr merge --delete-branch`, `gh api` ref-delete/PR-close `G203`/`G204`, Codex MCP PR close `G205`, or any path under `[deny]` `G304`) targets a tracked object or protected path. Every rule is individually configurable like a linter (`block`, `warn`, or `ignore`), and `[guard] enabled = false` turns off **all** guards in one line.
4. **Session & compaction continuity:** Maintain session lifecycle, `/clear` continuations, workspace shutdown (`location-shutdown`), and subagent ownership; remind agents on `SessionStart` (including Claude Code `SessionStart(compact)`) and `PostCompact` so owned artifacts survive crashes and context resets.

**What hooks intentionally do *not* do:** Hooks never delete anything, never call the network on tool paths, always fail open (`exit 0`, empty stderr, `<100 ms` budget), and never guess at dynamic command substitutions (`$(...)`), unknown env `$VAR` expansions, dynamic loops, custom wrapper scripts, cloud-resource lifecycles, or fields a given harness does not emit.

### What the `brot` skill does (and why it exists)

The companion Agent Skill ([`smorinlabs/bitrot-sanitation-skill`](https://github.com/smorinlabs/bitrot-sanitation-skill)) teaches your coding agent the **judgment and safe-cleanup workflow** that static hooks cannot perform:

1. **Fills hook blind spots:** Explicitly registers cloud resources (with print-only delete commands), scratch directories, custom objects, scripted/dynamic creations, and anything a harness's hook payload omits (such as Antigravity command stdout for PRs or Muse file writes).
2. **Validates & attaches blockers:** Reviews hook-captured `needs_validation` objects and records machine-checked (`pr-merged-or-closed`, `branch-merged`, `path-absent`, `object-cleaned`, `cloud-gone`) or agent-checked (`--text`) blockers before cleanup.
3. **Enforces safe cleanup & policy discipline:** Follows the iron law (*never raw-delete tracked items—even when `[guard]` is off*), checks `[clean] policy` and `brot object clean --dry-run` first, respects hard stops / deny lists / `Permanent loss` warnings / approval gates, reports honest `brot object restore` commands, adopts orphans only with user agreement, and writes the structured end-of-session report.
4. **Works even without hooks:** Detects when hooks are disabled or not firing (`brot doctor`) and continues registering and cleaning everything explicitly through the CLI.

---

## See It Work

### 1. Guardrails & Context Survival Inside Agent Sessions

With hooks enabled, set `[guard] mode` to `warn` or `block` (and optionally tune individual rules under `[guard.rules]`—or disable all guards with `[guard] enabled = false`) to intercept raw deletes targeting tracked objects or protected paths.

At session start or resume, `brot` reports newly cleared blockers and open agent blockers. If there are none, the agent gets no reminder. Run `brot object list` to see outstanding objects. On agents that support `post-compact`, the reminder after compaction includes those objects and their blockers.

```text
# Pre-tool guard catches an agent running `rm -rf` or `git worktree remove` directly:
brot pre-tool guard (blocked): raw delete targets tracked object obj_1 (worktree /work/app-fix). Use 'brot object clean obj_1' instead (or '--dry-run' first to inspect blockers and safety checks). [rules: G101 (guard.git-worktree-remove)]

# Post-compaction hook reminds the agent what it still owns after /compact:
brot: tracked objects and blockers after compaction (details: brot object list; brot blocker list --mine)
Tracked objects (1):
- obj_1 worktree · active · /work/app-fix (auto-detected; verify before cleanup)
Cleared since this session last saw them (1):
- blk_1 pr-merged-or-closed https://github.com/org/app/pull/42 · satisfied 2026-12-16 09:00Z · on obj_1 worktree /work/app-fix
```

### 2. Dry-Run Checks, Reversible Cleanup, and Restore

`brot object clean` rechecks existence, blockers, Git state, and risk before cleanup. Live linked worktrees default to `archive` mode—saving a Git backup ref plus staged/unstaged patches and non-ignored untracked files—so `brot object restore` works uniformly until the archive is purged. Pass `--mode backup-ref` if you prefer lightweight ref-only removal with no archive bundle.

**Use `--dry-run` to inspect without cleaning.** It always shows the full
plan, including paths, backup destinations, the active policy, refusal keys
and the plan fingerprint. A dot in the inventory means the root itself.
Each ignored directory counts once. Its entry count covers the files,
directories and links inside it.

| Command | What you see |
| --- | --- |
| `brot object clean obj_1 --dry-run` | The complete plan. Adding `--details` gives the same preview. |
| `brot object clean obj_1` | A short preview if confirmation is required, then the result and recovery information. |
| `brot object clean obj_1 --details` | The full plan at confirmation and after the result. This can clean the object. |

Compact previews can use `~` for your home directory and show the first
12 digits of an unambiguous Git commit ID. Detailed plans keep full IDs.
Copy the restore command from the result. It names the actual recovery
method. A planned destination, including a proposed `--preserve-local`
bundle, does not prove a backup exists.

Here is an excerpt for a validated worktree with an ignored private key.

```text
$ brot object clean obj_1 --dry-run
obj_1 blocked BROT506
  mode: archive
  policy: auto
  risk: soft-risk
  …
  Root for relative paths: /work/app-fix
  …
  refusal: BROT506:stateful-file (blocked) [soft-risk]
    These ignored files will be lost. Save a copy before cleaning.
    Check covers .env*, *.pem, *.db and *.sqlite* files.
    local/client.pem
  Permanent loss: ignored paths and contents (1)
    local/
  …
plan_fingerprint:
  sha256:…
```

**Save anything you need outside the worktree first.** Git-ignored files
are permanently excluded from the archive. Removing a link leaves its
external target intact. An overridden check still indicates risk.
Brot's `--force` permits named overrides and still requires the usual
consent. The separate Git `--force` line tells you whether Git will be
asked to force worktree removal.

**Inspect before you decide.** At an interactive table prompt, type `d` and
press Enter to see the full plan for that decision. You can repeat this.
Brot asks again with No as the default. Type `y` or `yes` and press Enter to
approve. Pressing Enter alone declines.

**Cleaning several objects.** For example, `brot object clean obj_1 obj_2`
handles two IDs in one invocation. Under `confirm-each`, you decide separately
and the first object may be cleaned before the second prompt. Under
`confirm-batch`, one decision covers the eligible objects shown together.
Blocked objects and commands that brot only prints are outside that decision.

For example, if you decline the second object under `confirm-each`, the
result includes the first object's recovery command and a count of each outcome.

```text
  Restore: brot object restore obj_1
obj_2 refused BROT205  low        Target: /work/b
  …
Partial failure: 2 total, 1 quarantined, 1 without consent
```

One approval does not guarantee every action will succeed. Check each result
before restoring anything. An interruption or `--fail-fast` can leave objects
marked `skipped`. Repeated IDs count once. Separate commands have separate
results. Narrow terminals stack labels and keep long values intact, so a
terminal may wrap a path or command on screen.

Use `--verbose` for diagnostics on stderr. Prompts also go to stderr.
`--plain` or `NO_COLOR` disables status colors. Pipes keep the requested
format. JSON, JSON Lines and name output stay unstyled with either flag.

The ignored-file check `K301` recognizes one file that `pr-merge-flow` can regenerate.
When the worktree contains a regular `PROJECTS.md` file, the default allow-list
accepts `.claude/pr-merge-flow.local.md` only as a single-link regular file
with exactly these three lines and a final newline.

```yaml
---
defer-target: PROJECTS.md
---
```

An edit present at inspection, including an extra preference, blocks automatic
cleanup. Avoid editing the worktree during removal. Git can delete ignored
files changed after the last check. Save custom preferences outside the
worktree before cleaning it. An explicit clean of a validated worktree can
still delete ignored files. To protect even the generated file, leave both
its path and `.claude/` out of `sweep.ignored-allowlist`.

After moving the private key out and checking the plan again, the worktree
in this example has two disposable ignored files left. The result names the
actual archive and Git backup ref. Restore is available until purge.

```text
$ brot object clean obj_1 --yes
obj_1 quarantined: Removed worktree /work/app-fix
  Archive: /data/quarantine/…/1/1/item/app-fix
  Backup ref: refs/brot/backup/1/1 -> 162b95ce…
  Restore: brot object restore obj_1
  Not recoverable from brot: 2 ignored paths and their contents.

$ brot object restore obj_1
obj_1 restored to /work/app-fix
```

---

## What `brot` Tracks and Cleans

| Object type | Auto-captured by hooks | Pre-clean checks | Delete modes (`--mode` / config) | Restore / behavior |
|---|---|---|---|---|
| `file`, `directory` | New files created outside any git repo (`C301`, Claude Code `Write`, Codex `apply_patch`, OpenCode pre-stat, Antigravity `write_file`/`write_to_file`, minus exclusions; opt-in shell redirects/`mktemp` `C302` and `git`/`gh repo` clone `C107`) | Sanity pass, symlink-escape check, deny list | `quarantine` *(default, 14d retention)*, `trash` *(macOS)*, `hard` | `brot object restore <id>` (quarantine) |
| `worktree` | `git worktree add` (`C101`), Claude Code `EnterWorktree` (`C108`) | Uncommitted and untracked files, worktree use, history and completion | `archive` *(default, 14d retention; stale entry falls back to `backup-ref`)*, `backup-ref`, `hard` | `brot object restore <id>` (`archive` restores HEAD, patches, and non-ignored untracked files; `backup-ref` restores HEAD/private refs from `refs/brot/backup/<id>/<k>`) |
| `branch` *(local)* | `git branch` (`C103`), `git checkout -b` (`C104`), `git switch -c` (`C105`), `git worktree add -b` (`C102`), `EnterWorktree` (`C108`) | Default branch and checkout guards, merge into base or verified merged pull request | `backup-ref` *(default, 14d retention)*, `hard` | `brot object restore <id>` (restores from `refs/brot/backup/<id>/<k>`; managed by `brot quarantine list`/`purge`) |
| `branch` *(remote)* | Opt-in `git push` (`C106`) or explicit registration | Default-branch hard stop (`BROT504:default-branch`), remote URL check, repo completeness (`backup-ref`), GitHub PR state via `gh` (`BROT504:pr-open` / `BROT504:pr-closed-unmerged` / `BROT504:unmerged`; auto-passes when already absent or merged PR matches exact remote SHA) | `backup-ref` *(GitHub default, 14d retention)*, `print` *(non-GitHub default)*, `hard` | Fetches exact remote SHA into `refs/brot/backup/<id>/<k>`, deletes via `--force-with-lease=refs/heads/<name>:<sha>`, and restores via `brot object restore <id>` (`print` mode prints the leased command and runs nothing) |
| `pr` | `gh pr create` (`C201`), REST `gh api .../pulls` (`C202`), Codex GitHub MCP (`C203`) *(Antigravity omits command stdout)* | Live PR state via `gh` (`BROT504:pr-open` if still open) | `close` *(default)* | Marks merged/closed PRs cleaned; open PRs require `--override BROT504:pr-open` and preserve the remote head branch (`preserved_branch`) |
| `cloud` | Passive hint only (`C401`); explicit registration | Optional human-supplied `--check-command` | Print-only | Prints stored `--delete-command`; never executes it |
| `custom` | Explicit (`--subtype`) | Blockers & status | Track-only | Marked cleaned via `brot object mark-cleaned <id>` |

- **Machine-checked and agent blockers:** Attach checked blockers (`pr-merged-or-closed`, `branch-merged`, `path-absent`, `object-cleaned`, `cloud-gone`) that `brot` evaluates itself, or free-text agent blockers (`--text`) that agents resolve explicitly. Nothing cleans while any blocker is open.
- **Session lineage & crash survival:** Tracks sessions across `/clear` (`continues`) and subagents (`spawned`), keeps forks isolated with a parent hint, detects crashed/dead sessions (`presumed-dead`), and marks their objects `orphaned` (never auto-cleaned) until a live session adopts them (`brot session adopt`).
- **Machine-readable everywhere:** Every command supports `--output table|json|jsonl|name` (and `--json`), backed by an append-only action log with session, harness, trust level, and machine provenance.

---

## Choose Your Setup

You always install the **`brot` CLI**, then pick how you want to connect your coding agents:

| Setup | What you get | Best when… |
|---|---|---|
| **CLI + Hooks + Skill *(Recommended)*** | Auto-tracking, session-start & post-compaction reminders, optional `[guard]` raw-delete interception, *plus* agent discipline for blockers, `[clean] policy`, restore, and end-of-session reports. | You use Claude Code, Codex, Muse, OpenCode, Antigravity, Borg One, Pi, or DeepSeek Harness and want the full workflow. |
| **CLI + Hooks only** | Silent auto-tracking, session/subagent lineage, reminders, and optional `[guard]` enforcement without adding a skill to your agent's prompt context. | You manage cleanup yourself via CLI or want minimal-prompt guardrails. |
| **CLI + Skill only** | Agents explicitly register objects, manage blockers, follow `[clean] policy`, and clean/restore only through `brot`—with zero hook setup or harness approval prompts. | Hooks are disabled/restricted, or you use an agent without a hook adapter. |
| **CLI only** | Local registry, blockers, safe-delete checks, quarantine, and restore from your terminal or scripts. | You want `brot` for manual or scripted workflows. |

---

## Installation

### 1. Install the `brot` CLI

Requires **Rust 1.96+** to build from source, and **Git 2.45.0+** to clean worktrees and branches (`gh` is optional for PR checks/closing).

```sh
# From a local checkout
cargo install --path . --locked

# Or directly from GitHub
cargo install --git https://github.com/smorinlabs/bitrot-sanitation.git --locked
```

After either installation, verify the binary and initialize `brot.db` **before starting your first agent session**. Hooks skip tracking and the delete guard until the database is ready.

```sh
brot --version -o json &&
brot doctor --fix
```

### 2. Connect Your Coding Agent(s)

The canonical agent workflow guide ships inside the `brot` binary with built-in progressive disclosure (`brot skill view`, `brot skill list`, `brot skill view <topic>`), and the companion `brot` skill is a thin wrapper pointing at it—so upgrading `brot` keeps agent guidance automatically up to date without plugin re-trust churn.

**Option A — One-command CLI setup (direct stubs + hooks where no detected plugin or existing hook covers that harness):**

```sh
brot skill status                        # inspect per-harness plugin vs. direct status
brot skill install --dry-run             # preview planned changes
brot skill install                       # install thin SKILL.md stubs + direct hooks (hands off Muse, Borg One, Pi & DeepSeek Harness hooks)
# Or target one harness / install skill stubs only:
brot skill install --harness opencode
brot skill install --skill-only
```

**Option B — Marketplace plugin bundle (Hooks + Skill):** Install the plugin from [`smorinlabs/bitrot-sanitation-skill`](https://github.com/smorinlabs/bitrot-sanitation-skill) (`brot skill install` skips detected plugins and Mode C symlinks, refuses conflicts `BROT503` on foreign files/groups unless `--force` is passed, and always preserves customized Claude Code / Codex hooks even with `--force`; preview with `--dry-run` before switching modes):

```sh
# Claude Code
claude plugin marketplace add smorinlabs/bitrot-sanitation-skill
claude plugin install brot@bitrot-sanitation-skill

# Codex (then open /hooks in Codex to trust the brot hooks)
codex plugin marketplace add smorinlabs/bitrot-sanitation-skill
codex plugin add brot@bitrot-sanitation-skill

# Muse
muse plugins marketplace add bitrot-sanitation-skill https://github.com/smorinlabs/bitrot-sanitation-skill.git
muse plugins install brot@bitrot-sanitation-skill
muse plugins approve brot

# OpenCode (v2.5.1+: installs packaged plugin; link skills/brot to ~/.agents/skills or ~/.config/opencode/skills)
opencode plugin add 'github:smorinlabs/bitrot-sanitation-skill#main::path:plugins/brot/opencode'
git clone https://github.com/smorinlabs/bitrot-sanitation-skill.git
mkdir -p ~/.config/opencode/skills
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/skills/brot" ~/.config/opencode/skills/brot

# Antigravity
git clone https://github.com/smorinlabs/bitrot-sanitation-skill.git
agy plugin install ./bitrot-sanitation-skill/plugins/brot

# Borg One (link skill, then add the [[hooks.*]] block from docs/setup.md to ~/.borg1/config.toml)
git clone https://github.com/smorinlabs/bitrot-sanitation-skill.git
mkdir -p ~/.borg1/skills
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/skills/brot" ~/.borg1/skills/brot

# Pi
git clone https://github.com/smorinlabs/bitrot-sanitation-skill.git
mkdir -p ~/.pi/agent/extensions ~/.pi/agent/skills
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/pi/brot.ts" ~/.pi/agent/extensions/brot.ts
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/skills/brot" ~/.pi/agent/skills/brot

# DeepSeek Harness (dsh): symlink skill + mount Cordis plugin in ${DSH_HOME:-~/.dsh}/cordis.patch.yml
git clone https://github.com/smorinlabs/bitrot-sanitation-skill.git
DSH_HOME_DIR="${DSH_HOME:-$HOME/.dsh}"
mkdir -p "$DSH_HOME_DIR/skills"
ln -s "$PWD/bitrot-sanitation-skill/plugins/brot/skills/brot" "$DSH_HOME_DIR/skills/brot"
# See docs/setup.md for the 3-line "$DSH_HOME_DIR/cordis.patch.yml" entry (or `dsh plugin --profile <name> add`)
```

**Skill only** (no hooks): clone `bitrot-sanitation-skill` and symlink only `plugins/brot/skills/brot` into your skills directory (e.g., `~/.agents/skills/brot` or `~/.claude/skills/brot`).

**Hooks only** (no skill): copy the minimal per-harness hook config from **[`docs/setup.md`](docs/setup.md#mode-b-hooks-only-no-skill)** (or run `opencode plugin add 'github:smorinlabs/bitrot-sanitation-skill#main::path:plugins/brot/opencode'` on OpenCode / symlink only `plugins/brot/pi/brot.ts` on Pi).

See **[`docs/setup.md`](docs/setup.md)** for full copy-paste recipes across all four modes, and [`bitrot-sanitation-skill`](https://github.com/smorinlabs/bitrot-sanitation-skill#readme) for harness upgrade and re-trust steps.

### 3. Verify

If you installed hooks, start a new agent session. Run the health check in your terminal.

```sh
brot doctor
```

`brot doctor` reports database health, hook declarations, consent, and recent events. On a machine with no database yet, it says `no database at <path> yet: run 'brot doctor --fix' to create it; hooks record nothing until it exists`, still lists the hooks per harness (their declaration and trust, with no event counts), and creates nothing. Its attribution summary covers seven days across the machine. [Verify the current agent shell](docs/setup.md#check-the-current-agent-shell) with a disposable registration. After upgrading `brot`, run `brot doctor --fix` once to apply any schema migration.

---

## Common Usage

### Front-Door Status, Safe Sweep & Read-Only Safety Checks (`brot status`, `brot sweep`, `brot check`)

Start with `brot status` (100% strictly read-only—never creates or migrates the database, never writes Git indexes, skips cloud `--check-command`, and runs no filter command that a repository's own Git settings name) to see every tracked item in scope grouped into `Ready to sweep`, `Not finished`, `Data at risk`, `Needs review`, `Blocked`, `Other sessions`, `Unknown`, and `Pinned` (plus a concise `Quarantined` footer) with inline `[K###]` check codes. Run `brot sweep` to auto-reconcile and safely clean every low-risk reversible item in authority with zero overrides (`brot sweep` never accepts `--force`, `--override`, or `--force-agent`).

```sh
brot status                          # compact 1-row-per-object table with Scope: header & [K###] checks
brot status --details                # expand all 4-state safety checks (pass|block|unknown|skip)
brot status --explain obj_1          # explain every check for one object
brot status --offline --json         # zero-network JSON output
brot sweep --dry-run                 # preview exactly what sweep would reconcile or clean
brot sweep                           # reconcile + reversibly clean ready items under [clean] policy
brot sweep --fetch                   # refresh refs/remotes/* only (non-interactive) before sweeping
brot sweep --local-only              # read PRs but skip live remote-branch deletion
brot check list                      # inspect the 25 fixed, non-configurable safety checks (K101-K405)
brot check view K301                 # full 4-state semantics & RefusalKey mapping for one check
```

A hook sees the command an agent runs, not what a script does inside it. So `brot status` and `brot session report` also list worktrees and branches that are not tracked and were created while a command of the calling session ran, under `Possibly yours`, each with the command that registers it. `brot` only asks: several agents can have a command running at once, so the agent registers only what its own command created and leaves the rest.

### Register Objects & Blockers

Use your own worktree path and pull request URL. `-o name` returns the registered object's ID so later commands in the same shell target that worktree.

```sh
worktree_id=$(brot object register -o name --type worktree ../app-fix \
  --blocked-by-pr https://github.com/org/app/pull/42) &&
brot blocker add "$worktree_id" --text "wait for QA sign-off"
```

Register a scratch file, list outstanding objects and blockers, and evaluate the pull request condition.

```sh
brot object register --type file ~/tmp/export.csv \
  --note "scratch benchmark output" &&
brot object list &&
brot blocker list --mine &&
brot blocker evaluate
```

### Finish work another session started

The session that created a worktree might still be busy elsewhere. A worker can
record that it has finished using that worktree even if a hook missed the
handoff. Inspect the repository first. The example uses `obj_12`, a worktree
matched by its full path, and `ses_2`, the worker's local session.

```sh
brot status --repo . --details -o json
brot handoff list obj_12 -o json
brot handoff complete obj_12 --reason "Finished the assigned fix" \
  --evidence "PR 42 merged and the tests passed"
```

For outstanding items the owner can see the worker's receipt in
`brot session report`. A receipt records the reporting session, time,
reason and evidence. A completed task can still have an active worktree.
Check `status` separately. A single report can name several IDs. Brot
writes them together or leaves them all unchanged.

Use `brot handoff list` to find your own objects and receipts, including
retained records after cleanup. Use `brot handoff list obj_12` to see
the full history of a specific object. A cleaned branch leaves the
outstanding list in `brot session report`.

Brot recognizes the session variables of 18 agents (listed in
[design §10.2](docs/design.md)). An agent started by another agent inherits
the outer agent's variable. When brot finds several sessions and cannot tell
which one is calling, it stops with `BROT402` instead of guessing. That
applies to changes and to reads about the caller's own session, such as
`brot status` and `brot object list`. Reads with an explicit scope, such as
`--all`, still work.

To continue, put the worker's own session in front of that one command:
`BROT_SESSION=<harness>:<id> brot status`. The error lists the exact values
it found, and so does `ambient_sessions` in `brot session current -o json`.
Do the same if the nested agent provides no session variable of its own. In that case
`--session` alone cannot override a parent's identity on writes. Do not
export `BROT_SESSION` in a shell that starts agents. They would inherit it,
and brot would credit their work to that session.

If the worker will handle cleanup, the sole owner can first record
`brot handoff assign obj_12 --to ses_2 --reason "Finish the fix"`. An owner
can withdraw a claim or assignment with
`brot handoff revoke obj_12 --reason "Work resumed"`. A new assignment is
then required. For concurrent users, keep a separate blocker for each
dependency. An assignment alone does not hold an object open.
A verified continuation can see and revoke the original owner's assignment
and release its own holds. A live successor of a different co-owner still
protects the object. An inferred link grants no control. An eligible replacement can take over
a claim after its worker ends. For a missed end hook, Brot uses its normal
process, transcript and session-list checks. Inconclusive evidence preserves
the current claim. Another worker cannot cancel it by reporting completion.

| `[clean] ownership` | When can the worker request targeted cleanup? |
| --- | --- |
| `strict` | Completion only. The owner or an authorized successor handles cleanup. |
| `balanced` (default) | The sole owner assigned the worker or the worker records an explicit user instruction covering those IDs. |
| `permissive` | A worker can claim responsibility with a reason, evidence and the expected Git tip. |

Project settings can only tighten ownership. `[clean] policy` independently
governs consent. The examples assume cooperative clients under the same OS
account. Session IDs and `--on-behalf-of user` are for attribution. They
cannot authenticate another process or prove the user gave permission.

For a missed handoff with explicit user approval, the worker can make a
claim instead of reporting completion alone. Use the full verified PR head
commit for `$tip`. A claim never deletes anything.

```sh
brot handoff claim obj_12 --head "$tip" --on-behalf-of user \
  --reason "User assigned this worktree cleanup" --evidence "PR 42 merged" -o json
```

Check that `objects[0].recorded` equals the worker's `candidate`. Otherwise
the receipt explains why cleanup was deferred. If eligible, preview the exact
ID with `brot object clean obj_12 --dry-run -o json`. Review the effects and
ignored files. After approval, use `clean.plan_fingerprint` from the accepted
preview as `$fingerprint` in the following command.

```sh
brot object clean obj_12 --yes --expect-plan "$fingerprint"
```

A claim applies only to the worker's targeted Git cleanup. It never expands
`sweep` scope. Worktrees require `archive` and branches require `backup-ref`.
Brot verifies the reported tip, merge evidence, data checks, and remote
protections. An override cannot authorize a worker. Clear the worktree
before the local branch, then the remote branch. Preview each after the
previous one finishes.

If a PR merged after the last check, use `brot blocker evaluate --object obj_12`
to recheck just this object's conditions. Retry the claim if the check
passes. Keep other sessions' holds in place. If cleanup must wait, use
`handoff complete` to release the worker's claim. New notes and status
refreshes can change the approved preview. Preview again before proceeding. Restoration,
re-registration or adoption invalidates old claims. A worker cannot use
a claim to restore a target or purge the owner's backups. Configured
retention and size limits continue to apply.

An object a person registered at the terminal may have no session owner.
That person retains control over manual cleanup and backups. An agent
with specific user approval can record an explicit adoption through
`brot object adopt obj_12 --on-behalf-of user`. Adoption changes ownership.
Use a completion receipt alone when the task is simply to report progress.

If an owner crashed without an end hook, `brot object adopt obj_12` can
check the process, transcript and harness directly. Later commands check
again before relying on that evidence. A returning owner or an inconclusive
check stops the takeover. A missing transcript by itself never proves
inactivity. If Brot already confirmed the session was inactive before
transcript removal, that finding stands while the other checks still
support it. No global repair or change to the original session is required.

Registering the same object again cannot establish that a previous owner
is inactive. Use `brot object adopt` to take responsibility for abandoned
work or `brot handoff complete` to report that you finished using it.

Restoring from quarantine preserves existing owners. An unverified hook
report of a deletion also preserves them, even if the artifact is registered
again. When a confirmed closed record is reused for a new artifact, Brot
marks the new registration as `revived`.
Older records without that marker retain their prior owners if ownership
is ambiguous.

Brot stores receipts as structured notes in the existing schema 16 action
log. An older schema 16 client can read the database but does not enforce
these ownership rules. Brot 0.12.0 uses schema 15 and cannot open schema
16. Check for `handoff-v1` in `brot --version -o json` before using these
commands. On `BROT501`, preserve the handoff in text and continue without
changing the database. Imported receipts are history only. Match portable
Git identities again on the receiving machine.

### Park unfinished work or clean up recreated commits

Use [local preservation](docs/local-preservation.md) for one explicit,
reversible archive. Start with
`brot object clean obj_12 --preserve-local --dry-run -o json`.
Review the recovery plan before giving consent. Archive the worktree first,
then preview its branch separately.

Verified recreated commits follow normal retention. Unpublished or uncertain
work gets a protected, independently verified local Git bundle. A second
copy on this computer cannot protect against losing the device. The guide
covers recovery, purge limits and one-time delegation from a human terminal.

### Wait for a worktree to become safe to clean

Use `brot watch` for a single event. A process exit starts a fresh
evaluation. A parent shell in a subdirectory can still block the archive.
If the shell changes directory, it can keep running. Only request both
PIDs with `--all` if you need both processes to exit.

* [Observe a directory without deleting anything](docs/watch.md#example-1-tell-me-when-a-directory-is-no-longer-in-use) with `--path-unused`.
* [Wait for the owning session and clean up afterwards](docs/watch.md#example-2-clean-up-after-an-agent-finishes-in-a-merged-worktree) with `--session-ended`.
* [Let an independent agent wait for a worktree](docs/watch.md#example-3-let-an-independent-agent-wait-for-a-worktree) with `--object-unused`, `--unused-for` and `watch wait`.
* [Wait for a recorded decision](docs/watch.md#watch-a-recorded-decision) with `--blocker-cleared`, `--handoff-completed` or `--pr-merged`. These record-only watches can wake a waiting caller while the worktree remains busy.
* [Check what counts as use](docs/watch.md#how-brot-detects-use) with
  `brot watch inspect --object obj_12`. This includes the private Git
  directory, registered owners and visible processes. A clear observation
  alone never authorizes cleanup.

From outside the tree, preview the exact registered worktree and its local
branch. In this example `12345` is a live process ID, `obj_12` is the
worktree and `obj_13` is the branch. Omit the second object to keep it.

```sh
brot watch create --pid 12345 --action clean \
  --object obj_12 --object obj_13 --dry-run -o json
```

Review the targets, commit and effects. Use the accepted
`watch.plan_fingerprint` as `$fingerprint`. The detached runner can wait
for the creating session to end. It installs no service.

```sh
brot watch create --pid 12345 --action clean \
  --object obj_12 --object obj_13 --expect-plan "$fingerprint" \
  --yes --detach
```

Use the returned ID to inspect the result, including a timeout or partial
cleanup. The default expiry is one hour. Use `brot watch cancel watch_1`
before delivery to withdraw the request.

```sh
brot watch list --all
brot watch history watch_1
```

See [One-shot watches](docs/watch.md) for multiple processes, unused paths,
session ends, callbacks, scoped exceptions and crash recovery.

### Preview, Clean & Restore

After QA signs off, run `brot blocker resolve` with the QA blocker ID from `brot blocker list --mine`. Once both blockers have cleared, preview the worktree clean (live worktrees default to `archive`; pass `--mode backup-ref` for ref-only removal without an archive bundle).

```sh
brot object clean "$worktree_id" --dry-run
```

Check the root and copy any needed files under `Permanent loss` outside the worktree. When the plan looks right, run the cleanup. The default policy can proceed without prompting outside a terminal.

```sh
brot object clean "$worktree_id"
```

To undo the cleanup before the archive is purged, restore the worktree.

```sh
brot object restore "$worktree_id"
```

You can also list held quarantine items (with recorded payload sizes) and Git backup refs (`refs/brot/backup/…`), and preview which ones are past retention (`14d` default) or over the `10GiB` oldest-first size cap. By default (`delete.auto-purge = "notify"`), `brot` never spawns hidden background writers on read commands—it emits `"maintenance_due": true` in JSON output and a concise `stderr` reminder on TTYs (`brot quarantine purge --dry-run`; run `brot maintain` for combined reconcile + purge, or set `delete.auto-purge = "on-write"`—legacy alias `"background"`—for opt-in detached purging on write commands, or `"off"` to disable reminders). Purging a worktree archive also deletes its linked backup ref(s) without running `git gc`.

```sh
brot quarantine list
brot quarantine purge --dry-run
```

### Track Cloud Resources (Never Auto-Deleted)

Register the service and print its deletion command. `brot` leaves the service running and the registration outstanding.

```sh
cloud_id=$(brot object register -o name --type cloud \
  gcp/my-proj/us-central1/run.service/api \
  --delete-command '["gcloud","run","services","delete","api",
                     "--project","my-proj","--region","us-central1"]') &&
brot object clean "$cloud_id"
```

Check the project, region, and service name. If you intend to delete that service, run the printed `gcloud` command yourself and confirm with the provider that the service is gone.

Only then record the cleanup in the same shell. This example has no `--check-command`, so `mark-cleaned` accepts your confirmation and reports `[not verifiable]`.

```sh
brot object mark-cleaned "$cloud_id"
```

### Inspect & Explain Hook Rules (`brot rule`)

Every deterministic hook rule lives in a central registry (`54` built-in rules plus user-defined `[[recognize.custom-rules]]` `UC001`–`UC999`, `[[close.custom-rules]]` `UX001`–`UX999`, and `[[guard.custom-rules]]` `UG001`–`UG999`) with both a **Ruff-style fixed code** (`C101`–`C401` capture, `X101`–`X305` auto-close, `G101`–`G306` guard, `P101`–`P107` parse, `UC`/`UX`/`UG` custom) and a descriptive name (`guard.git-push-delete`, `close.gh-pr-merge`, or `close.custom.<name>`). You can reference any rule interchangeably by fixed code or full ID in both CLI commands and `brot_config.toml`—and `brot rule` never opens or creates SQLite:

```sh
brot rule list                                  # every built-in & custom rule with code, family, default, state
brot rule list --family close --show-origin     # filter by family (capture|close|guard|parse), harness, or state
brot rule list --source custom                  # list only user-defined custom rules (UC/UX/UG)
brot rule view X202                             # full description, matching criteria, examples & config
brot rule view close.gh-pr-merge                # same rule by full ID (unique short keys also work)
brot rule explain "gh pr merge 42 --squash"     # preview capture, close & guard matches under active config
brot object list --all --bypassed               # audit out-of-band closes that bypassed keep/blockers/cleaning/quarantine
brot object list --all --unverified-close       # list remote/PR auto-closes awaiting verification
brot object list --all --older-than 14d         # list outstanding objects at least 14 days old
brot object list --all --past-sla               # list outstanding objects past their effective SLA
brot reconcile --all --dry-run                  # preview unverified-close checks, stale-open sync, and SLA status
brot reconcile --all                            # verify unverified closes once, sync drifted open objects, report SLA
```

### Health, Discovery, Orphans & Database Maintenance

```sh
brot db init                           # idempotently initialize or migrate the database
brot maintain --dry-run                # preview reconcile + expired quarantine purge
brot maintain --yes                    # run explicit foreground maintenance (reconcile + purge)
brot doctor                            # strictly read-only check of statuses, blockers, hooks, and attribution
brot doctor --discover                 # list unregistered worktrees and branches near tracked repos
brot doctor --fix                      # apply status updates, migrate schema, and recover interrupted cleans
brot session list                      # read-only list of sessions with liveness checks
brot session adopt ses_1 --session ses_2  # adopt ses_1's orphaned objects into ses_2 (omit --session inside an active agent session)
brot db export --output-file backup.json
brot db prune --cleaned-before 2026-01-01 --dry-run
```

---

## Why You Can Trust It

- **Protected paths.** Neither `--force` nor `--force-agent` can bypass the effective deny list. `brot` never follows a symlink out of a target tree: it removes or moves only the link and lists it in the plan.
  - **Always protected.** `/`, `$HOME`, the database files, and protected directory trees including `/System`, `/usr`, `/bin`, `/sbin`, `/etc`, `/Library`, `~/.ssh`, `~/.gnupg`, and `brot`'s data directory.
  - **Protected by default.** A user or system configuration can name an exact primary Git repository root in `deny.unprotect` to lift protection for that root and its `.git` directory. This cannot lift a protected directory prefix.
- **Untrusted-repo defense:** Project configs (`.brot/brot_config.toml`) can only *tighten* safety—they can raise `[clean] policy` toward confirmation or `[guard] mode` toward `block`, but trying to loosen policy, weaken guard, enable `hard` delete, or register executable check commands fails validation (`BROT203`).
- **Fail-open, low-latency hooks:** `brot hook` always exits `0`, writes nothing to stderr, makes zero network calls on tool paths, stays within a `<100 ms` p95 tool-hook budget, and never edits harness config files.
- **Trust levels on every registration:** Sources rank `human > agent-requested > agent > hook > unattributed`. Hook-detected objects start with `needs_validation` and cannot be cleaned until validated (`brot object validate <id>` or `--keep` to pin).
- **Crash recovery:** Every clean writes a claim row before acting; an interrupted clean is recovered by `brot doctor --fix` without losing track of partial state.

---

## Configuration

`brot` merges configuration in order: system (`$XDG_CONFIG_DIRS/brot/brot_config.toml`) → user (`$XDG_CONFIG_HOME/brot/brot_config.toml`, default `~/.config/brot/brot_config.toml`, or `--config` / `BROT_CONFIG`) → project (nearest `.brot/brot_config.toml` up to the repo root).

Use this example in your **user configuration** (default `~/.config/brot/brot_config.toml`). Project files cannot set `delete.quarantine-retention`, `delete.quarantine-max-size`, `delete.auto-purge`, `delete.notify-when-non-tty`, `[close]`, or `[reconcile]` runner/network/interval keys, even to their defaults (project files may only tighten `[reconcile] sla` / `[reconcile.sla-by-type]` shorter than the effective user/system SLA). An invalid project configuration fails validation with `BROT203` and can leave the pre-tool guard inactive.

```toml
[clean]
# confirm-each < confirm-batch < auto-low-risk < auto (default) < direct
policy = "auto-low-risk"
ownership = "balanced"  # strict | balanced (default) | permissive

[sweep]
remote-branches = "auto"          # auto (default, Rung 4 hardened backup-ref) | off (user/system only)
# ignored-allowlist = ["target/", "node_modules/", ".venv/", "__pycache__/", ".pytest_cache/", ".hypothesis/", ".mypy_cache/", ".ruff_cache/", ".import_linter_cache/", ".build/", ".DS_Store", ".claude/pr-merge-flow.local.md"] # user/system only; projects may only tighten to a subset
# protected-branches = ["develop", "staging", "production", "prod", "release/*", "hotfix/*"]

[delete]
mode = "quarantine"               # file/directory default: quarantine | trash | hard
quarantine-retention = "14d"
quarantine-max-size = "10GiB"     # oldest-first eviction cap (0 or unlimited disables)
auto-purge = "notify"             # notify (default) | on-write (alias: background) | off
notify-when-non-tty = false       # emit notify stderr line when non-TTY (still obeys -q)

[delete.mode-by-type]
worktree = "archive"              # archive (default) | backup-ref | hard
branch = "backup-ref"             # backup-ref (default) | hard
remote-branch = "backup-ref"      # backup-ref (GitHub default) | print (non-GitHub default) | hard
pr = "close"                      # close (keeps remote head branch)

[guard]
enabled = true                    # set false to turn off ALL guards in one line
mode = "block"                    # off (default) | warn | block

[guard.rules]
# Configure individual guard rules by short name or fixed code (block | warn | ignore):
git-push-delete = "warn"          # same as G104 = "warn"
G202 = "warn"                     # opt-in guard for `gh pr merge --delete-branch`
G302 = "ignore"                   # silence `trash` / `mv ... ~/.Trash` guard

[close]
enabled = true                    # post-tool auto-close capture (user/system config only)

[close.rules]
# Disable individual auto-close rules by short name or fixed code (on | off):
X202 = "on"                       # record `gh pr merge` (with or without `--delete-branch`)

[reconcile]
mode = "notify"                   # notify (default) | on-write (alias: background) | off (user/system only)
notify-when-non-tty = false       # emit notify stderr line when non-TTY (still obeys -q)
local-interval = "6h"             # cadence between background local open-item scans
network = true                    # enable background gh/remote checks (user/system only)
network-interval = "24h"          # cadence between background network open-item scans
verify-after = "1m"               # settle delay before verifying an unverified hook close
verify-window = "24h"             # window during which unverified closes auto-verify once
max-network-checks = 50           # per-run cap on gh/remote calls
sla = "14d"                       # global open-item SLA ("0" or "off" disables; projects may only tighten)

[reconcile.sla-by-type]
# Optional per-type SLA overrides (file, directory, worktree, branch, remote-branch, pr, cloud, custom):
worktree = "7d"
pr = "7d"

[recognize]
enabled = true                    # set false to turn off all auto-capture rules

[recognize.rules]
# Configure individual capture rules by short name or fixed code (on | hint | off):
C106 = "on"                       # opt-in capture for `git push` remote branches
git-clone = "on"                  # same as C107 = "on"

[recognize.parse]
# Shell command normalizers used during capture (true | false):
P102 = true                       # unwrap `bash -lc '...'` / `sh -c '...'`

# User-defined custom rules (user/system config ONLY; refused in project `.brot/brot_config.toml` with BROT203):
# Codes auto-assign UG001..UG999 / UX001..UX999 / UC001..UC999 if omitted and work in `[*.rules]` and `brot rule`.
[[guard.custom-rules]]
name = "limactl-delete"
code = "UG101"
argv-prefix = ["limactl", "delete"]
exclude-any-flag = ["--dry-run"]
target = "command"                # "command" | "tracked-path"
action = "block"                  # "inherit" | "ignore" | "warn" | "block"
reason = "Clean Lima VMs through brot instead of raw limactl delete"

[[close.custom-rules]]
name = "limactl-delete"
code = "UX101"
argv-prefix = ["limactl", "delete"]
exclude-any-flag = ["--dry-run"]
action = "on"                     # "on" | "off"
object-type = "custom"
subtype = "lima-vm"
locator-from = "last-arg"

[[recognize.custom-rules]]
name = "cp-clone-dir"
code = "UC101"
argv-prefix = ["cp"]
require-any-flag = ["-R", "-r", "-a"]
action = "on"                     # "on" | "hint" | "off" (cloud rules must use "hint" or "off")
object-type = "directory"         # file | directory | worktree | branch | remote-branch | pr | cloud | custom
locator-from = "last-arg"         # last-arg | arg:<n> | flag:<name> | stdout-line
```

Inspect the effective merged settings and verify layer rules anytime:

```sh
brot config view --show-origin
brot config validate
```

---

## Platform Notes

- Cleaning a worktree or branch requires **Git 2.45.0+**.
- `--mode trash` is available on **macOS only**.
- An item on a different volume from `brot.db` is quarantined beside itself in `<parent>/.brot-quarantine-<uid>/` rather than copied across volumes.
- Database defaults to `$XDG_DATA_HOME/brot/brot.db` (`~/.local/share/brot/brot.db`; override with `BROT_DB`) and must sit on a local filesystem (WAL mode).

---

## Documentation

- **[`docs/setup.md`](docs/setup.md)** — Complete setup recipes for Hooks + Skill, Hooks only, Skill only, and CLI only across all 7 harnesses
- **[`docs/watch.md`](docs/watch.md)** covers one-shot events, deferred cleanup and action history.
- **[`docs/hook-contract.md`](docs/hook-contract.md)** — Wire protocol, stdout envelopes, guarantees, and `brot doctor` hook detection rules
- **[`docs/design.md`](docs/design.md)** — Architecture, SQLite schema, safe-delete pipeline, and configuration rules
- **[`docs/requirements.md`](docs/requirements.md)** — Functional requirements and decision log
- **[`evals/README.md`](evals/README.md)** — Level 1 deterministic hook evaluation corpus, capability matrix, and multi-harness simulation suite
- **[`smorinlabs/bitrot-sanitation-skill`](https://github.com/smorinlabs/bitrot-sanitation-skill)** — Companion 7-harness plugin bundle and `brot` skill

## Development

```sh
make check          # verify Rust >= 1.96, just, git, cargo-nextest, cargo-deny
just test-changed   # fast inner-loop TIA: run only tests impacted by current changes (optional [base] or --dry-run/--json)
just all            # fmt-check, tool versions and script tests (need python3), clippy -D warnings, check, nextest + doctests, cargo-deny, no-tokio
just test-slow      # slow integration, PTY, mount, and hook latency benchmark tests
just release        # build optimized binary at target/release/brot
just doctor         # report on the Rust version, the hooks, the size of target/debug, and leftover worktrees
```

If you use [mise](https://mise.jdx.dev) or [Flox](https://flox.dev), `mise install` or `flox activate` gives you `just`, `lefthook`, `cargo-nextest`, and `cargo-deny` at pinned versions. Both are optional, and Rust still comes from `rustup`. The Flox environment does not support Intel Macs. If mise already manages your shell, it reads `mise.toml` as soon as you enter the folder, and it can download a listed tool the first time you run it. To change a version, edit `mise.toml` and `.flox/env/manifest.toml`, plus the workflow files if CI pins that tool, and run `flox activate` once to update the lock file. `just check-tool-drift` names any file that still differs.

Everyday builds carry no debug info, to keep `target/` small, and embed stable dev build facts (`commit = "dev"`, `built = "1970-01-01T00:00:00Z"`) so commits and checkouts do not force a root recompile; release/profiling builds (or `BROT_EMBED_BUILD_INFO=1` / `SOURCE_DATE_EPOCH`) embed the real 12-char Git commit SHA and UTC timestamp. For a debugger or complete backtraces, run `just build debugging` (binary at `target/debugging/brot`), or `cargo nextest run --cargo-profile debugging` for tests. For a profiler, `just build profiling` keeps release speed and adds file and line numbers.

`rust-toolchain.toml` pins the Rust version for development. `rustup` installs it on the first build, and brot still builds with Rust 1.96.

Cargo never removes old build output, so it piles up with every version:

- `just clean` removes brot's own output and keeps compiled third-party packages. `just clean-all` removes everything. Both wait for a running build.
- `just hooks-install` turns on the optional Git hooks in `lefthook.yml` (needs [lefthook](https://lefthook.dev/install) and `python3`):
  - `post-merge`: after a pull that changes brot's version, cleans this workspace's old build output (skips if a build is running).
  - `pre-push`: runs the full active workspace test suite + doctests on non-doc pushes while fast-skipping pure docs-only and delete-only pushes (`BROT_PREPUSH_TESTS=changed` runs diff-scoped TIA + doctests; `BROT_PREPUSH_TESTS=0` or `LEFTHOOK_EXCLUDE=test-changed` skips tests with a 1-line rationale).
- `just seed-target <checkout>`, in a new worktree, copies the third-party packages compiled in another checkout of this repository. The first build then compiles only brot's own packages and any that differ.
- A finished worktree keeps its own `target/`. Remove the worktree through `brot` once its PR merges.
