# P32: `brot skill` Command & Thin-Wrapper Skill Cutover

> **Repos:** `bitrot-sanitation` (CLI — `P32`, targeting `v0.11.0`) and `smorinlabs/bitrot-sanitation-skill` (companion plugin bundle, targeting `v0.4.0`).
> **CLI Standard:** Pinned to **CLI Design Standard v1.4.15** (`standard` tier, Standard noun-verb profile — matching `CONFORMANCE.md`).
> **Settled decisions (2026-12-18):**
> 1. **Setup mode (no plugin installed):** Rex-style direct install where clean (skill stub everywhere + direct hooks for OpenCode, Antigravity, Claude Code, Codex), plugin-first detection (never double-install), native plugin handoff for Muse, plus `--skill-only` and `--dry-run`.
> 2. **Guide mode:** Compact live environment header by default on the overview (read-only, fail-open, zero network), purely static on Layer 2 topic pages, and `--static` to suppress live state.
> 3. **Command verbs:** `brot skill view [<topic>]`, `list`, `status`, `install`, `uninstall` (zero CLI Design Standard v1.4.15 R2.1 waivers; matches `brot object/config/rule view|list`).
> 4. **Plugin version floor:** Raise `bitrot-sanitation-skill`'s `compat.toml` floor to `>=0.11.0, <0.12.0` at thin-stub cutover, keeping the stub's `--help` fallback as a safety net for older binaries.
> 5. **Hook/guard text scope:** Defer JIT `brot skill view <topic>` pointers in `SessionStart` / `PostCompact` / `[guard]` output to a follow-up so Phases A–B stay strictly scoped to `brot skill …` with zero churn on existing hook snapshots.

---

## 1. Goal & Architecture

Move the canonical agent workflow guide and reference material out of `smorinlabs/bitrot-sanitation-skill` and into the `brot` binary so that:

- Upgrading `brot` automatically updates agent instructions and matches the exact installed version's commands, policies, and refusal semantics.
- Agents get **progressive disclosure** from the CLI itself instead of a single ~500-line dump (whether or not the companion skill is installed).
- Users get a one-command Rex-style onboarding experience (`brot skill install` / `status` / `uninstall`) that cleanly coexists with the `smorinlabs/bitrot-sanitation-skill` marketplace plugin without double-installing skills or hooks or triggering Codex/Muse re-trust churn on future CLI releases.

---

## 2. Progressive-Disclosure Content Architecture

### Layer 0 — Thin `SKILL.md` stub (~15–20 lines)

Identical core stub across `bitrot-sanitation-skill/plugins/brot/skills/brot/SKILL.md` and the file written by `brot skill install`:

- YAML frontmatter: `name: brot`, trigger `description`, and ownership marker `metadata: { brot-stub: "1" }`.
- HTML comment recording origin (`Installed by "brot skill install". Remove with "brot skill uninstall".` for CLI installs; plugin variant notes plugin ownership).
- **One non-negotiable invariant inline:** *"NEVER delete a tracked object except through `brot object clean` (no raw `rm`, `git worktree remove`, `git branch -D`, `gh pr close`, or cloud delete)."*
- **Bootstrap instruction:** Run `brot skill view` and follow its routing table.
- **Backward-compatibility fallback:** If `brot` is missing, tell the user how to install it and stop registering; if `brot skill view` fails (older `brot` < `0.11.0`), run `brot --version -o json`, `brot config view --show-origin -o json`, and `brot --help`.

### Layer 1 — Overview (`brot skill view`, strict budget ≤ 100 lines)

1. **Compact live environment block (~6 lines, omitted under `--static`):**
   - `brot` version & advertised capabilities
   - Effective `[clean] policy`, default soft-delete modes, and `[guard] mode` (or 1-line warning if config is invalid — fail-open)
   - Local DB readiness (`ready` vs. `not initialized — run 'brot doctor --fix'`)
   - Hook status for the **current detected harness only** (via existing session env vars from `context::resolve`, 1 line; omitted outside an agent session)
   - Note: *"Snapshot as of this call; always run `brot object clean <id> --dry-run` before mutating."*
2. **Core invariants:** dry-run first, obey `[clean] policy`, never pass `--on-behalf-of user` without explicit session approval, never use `--force-agent` unprompted, never run `brot quarantine purge` unprompted.
3. **Trigger-indexed routing table** mapping *"When you need to…"* directly to `brot skill view <topic>`.
4. **Top red flags** (high-value traps before opening a topic).

### Layer 2 — Static Topic Modules (`brot skill view <topic>` & `brot skill list`)

Compiled into `crates/core/src/skill/topics/*.md` via `include_str!` behind a typed `TopicSpec` registry (`slug`, `title`, `summary`, `when_to_read`, `keywords`, `body`) in deterministic order (R7.11):

| Topic slug | Covers | Target size |
|---|---|---|
| `registration` | Manual registration, status, listing, `needs_validation`, human-only `session link` | ~80–110 lines |
| `blockers` | Checked vs. agent blockers, `blocker evaluate`, `cloud-gone` | ~40–60 lines |
| `cleanup` | `[clean] policy`, dry-run sequence, soft-delete modes, `BROT502`/`BROT503`/`BROT504`/`BROT505` refusals, restore, adopt, purge | ~130–160 lines |
| `degraded-modes` | Missing binary, uninitialized DB, hook diagnostics, degraded fallbacks | ~60–80 lines |
| `end-report` | End-of-session reporting checklist & orphaned-object adoption | ~35–50 lines |
| `rules` | `[guard]`, auto-capture rules, and delegating to `brot rule list/view/explain` | ~40–60 lines |
| `cloud` | Cloud-object workflow (`--delete-command`, `--check-command`, `mark-cleaned`, print-only clean) | ~40–60 lines |

### Layer 3 — Live CLI Introspection

Topics never duplicate flag tables or rule catalogs; they point to `brot <cmd> --help`, `brot config view --show-origin -o json`, `brot rule list`, `brot rule view <id>`, and `brot object clean <id> --dry-run`.

---

## 3. CLI Interface Specification & Conformance (v1.4.15)

New top-level command group `Command::Skill(SkillCmd)` in `crates/cli/src/commands.rs`. Bare `brot skill` exits `2` (`CliError::MissingSubcommand`, R7.9).

| Command | Arguments & command-local flags | Behavior |
|---|---|---|
| `brot skill view [<topic>]` | `<topic>` (optional slug); `--all` (conflicts with `<topic>`); `--static` | Prints Layer 1 overview (with live env header unless `--static`), one Layer 2 topic (always static), or all layers (`--all`). Unknown `<topic>` exits `3` (`BROT301`, R6.2) with nearest-slug suggestion (R7.9). |
| `brot skill list` | none (alias `ls` per R1.6/R2.1) | Lists all topics in canonical order (`slug`, `summary`, `when_to_read`). `-o name` prints bare slugs one per line. |
| `brot skill status` | `--harness <HARNESS>` (repeatable, R3.7); `--project` | Read-only audit of skill stub and hook state across harnesses (`claude-code`, `codex`, `muse`, `opencode`, `antigravity`). Never mutates files or opens/creates `brot.db`. |
| `brot skill install` | `--harness <HARNESS>` (repeatable); `--project`; `--skill-only`; `--dry-run`; `-f/--force`; `-y/--yes` | Idempotently installs thin skill stub + clean direct hooks where no `brot` plugin exists. Skips plugin-managed harnesses. Hands off Muse hooks to native plugin instructions. |
| `brot skill uninstall` | `--harness <HARNESS>` (repeatable); `--project`; `--skill-only`; `--dry-run`; `-y/--yes` | Removes only `brot`-owned direct stubs and hook entries. Never mutates plugin caches; prints native plugin uninstall command for plugin-managed harnesses. |

### Exit Codes & Safety Rules (R6.1, R8.1–R8.6)

- `0`: success (including empty `list`, up-to-date `install`, nothing-to-remove `uninstall`).
- `1`: runtime I/O error (`BROT101`) or partial batch failure across harnesses (R6.3).
- `2`: usage error (`BROT201`) or missing consent (`BROT205`: `--force` overwriting a foreign skill/plugin file under `--no-input` without `--yes`, or declined TTY prompt).
- `3`: unknown topic (`BROT301`, R6.2).
- `5`: conflict (`BROT503`: foreign skill/plugin file present without `--force`, or malformed non-JSON settings file).
- `130`/`143`/`129`: signals (`SIGINT`/`SIGTERM`/`SIGHUP`, R9.6).

---

## 4. Reconciling CLI Install with Plugin Packaging (`D-16` Amendment)

- `brot doctor`, `brot hook`, and all read commands remain strictly read-only on harness config files.
- Only explicit, user-invoked `brot skill install` and `brot skill uninstall` may write harness files, using atomic temp+rename writes (R5.8), ownership markers (`brot-stub: "1"` / `// brot-managed: v1` / exact `brot hook <harness> …` entries), plugin-wins precedence, `--dry-run` previews, and zero mutation of foreign entries or plugin caches.
- **Per-harness policy:**
  - **Claude Code:** skip if plugin installed; else `~/.claude/skills/brot/SKILL.md` (or `.claude/skills/brot/SKILL.md`) + atomic merge in `~/.claude/settings.json` (or `.claude/settings.json`).
  - **Codex:** skip if plugin installed; else `~/.agents/skills/brot/SKILL.md` (or `.agents/skills/brot/SKILL.md`) + atomic merge in `~/.codex/hooks.json` (or `.codex/hooks.json`) + `/hooks` trust reminder.
  - **OpenCode:** skip if plugin installed; else `~/.agents/skills/brot/SKILL.md` + standalone `~/.config/opencode/plugins/brot.js` (or `.opencode/plugins/brot.js` under `--project` if supported; otherwise user-level note).
  - **Antigravity:** skip if plugin installed; else `~/.agents/skills/brot/SKILL.md` (or `.agents/skills/brot/SKILL.md`) + atomic upsert of top-level `"brot"` key in `~/.gemini/config/hooks.json` (or `.agents/hooks.json`).
  - **Muse:** skip if plugin installed; else `~/.agents/skills/brot/SKILL.md` (shared) and **never edit `managed_hooks_path` (Orca-owned)** — report `manual-plugin-required` and print `muse plugins marketplace add` / `install` / `approve`.

---

## 5. Phased Implementation

- **Phase A (`bitrot-sanitation`):** Core catalog (`crates/core/src/skill/`), embedded overview + 7 topics, `brot skill view` / `list`, compact live header + `--static`, `-o json`/`jsonl`/`name`, `"cli-skill-guide"` capability, clap command-drift test, size-budget test, snapshots.
- **Phase B (`bitrot-sanitation`):** `SkillInstallPort` + `FakeSkillInstallPort`, pure reconciliation & JSON patching, `src/skill_install.rs` atomic OS adapter, `brot skill status` / `install` / `uninstall`, `"skill-setup"` capability, integration tests, `D-16` amendment, `CONFORMANCE.md` / `docs/setup.md` / `README.md` / `PROJECTS.md`.
- **Phase C (`bitrot-sanitation-skill`):** Thin `SKILL.md` wrapper cutover, remove duplicated `references/*.md`, bump `compat.toml` to `>=0.11.0, <0.12.0`, add parity test against canonical templates, update docs and release notes.
- **Phase D:** Full workspace gates (`just all` in `bitrot-sanitation`, `just` / `uv` tests in `bitrot-sanitation-skill`, cross-repo parity checks).
