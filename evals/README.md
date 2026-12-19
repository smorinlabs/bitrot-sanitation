# `brot` Hook Evals, Central Rule Registry & Multi-Harness Simulation Suite

This directory holds the **RuleRegistry-backed capability matrix**, **hermetic
Schema v2 real-session evaluation corpus**, **scrubber / privacy hygiene gate**,
and **local live harness drift canary** for `brot`.

## Central Rule Registry & Linter-Style Hook Configuration

Every finite deterministic rule in `brot` is registered in one authoritative
place: [`crates/core/src/rules.rs`](../crates/core/src/rules.rs) (38 built-in
rules across `capture.*`, `guard.*`, and `parse.*`, plus user-defined
`[[recognize.custom-rules]]` `UC001`–`UC999` and `[[guard.custom-rules]]`
`UG001`–`UG999` in user/system `brot_config.toml`). Each rule has both a
**Ruff-style fixed code** (`C101`–`C401` capture, `G101`–`G306` guard,
`P101`–`P107` parse, `UC001`–`UC999` custom capture, `UG001`–`UG999` custom
guard) and a descriptive name (`guard.git-push-delete` / `git-push-delete`, or
`guard.custom.<name>` / `custom.<name>`), usable interchangeably in CLI
commands and `brot_config.toml` (`[guard.rules]`, `[recognize.rules]`,
`[recognize.parse]`).

Inspect rules, matching criteria, effective states, and how any shell command
is classified directly from the CLI (never opens SQLite):

```sh
brot rule list [--family capture|guard|parse] [--source builtin|custom] [--harness <h>] [--state <s>] [--show-origin]
brot rule view G104                # or `brot rule view guard.git-push-delete` / `UG101`
brot rule explain "<shell-cmd>"    # shows active & suppressed capture + guard hits with codes
```

Turn off **all** pre-tool guards with one line in `~/.config/brot/brot_config.toml`
(even if `guard.mode = "block"` or `[guard.rules]` is set, and a repo-local
`.brot/brot_config.toml` cannot re-enable it):

```toml
[guard]
enabled = false
```

## Architecture: Two Levels & Four Simulation Layers

### Level 1 — Deterministic Hook Evals (this repo + `bitrot-sanitation-skill`)

[`capabilities.toml`](capabilities.toml) maps every rule in `RuleRegistry` plus
lifecycle, guard-mode, cleanup, and boundary behaviors across all 5 harnesses.
Every `(capability, harness)` cell MUST be proven by an executed behavioral
assertion in Layer B matching its declared verdict.

| Layer | What it tests | Needs harness CLIs? | Where it runs |
|---|---|---|---|
| **Layer A** | Pure recognizer & delete-guard replay (`recognize_command_with_config`, `recognize_deletes`) asserting exact rules, parsed target identities, recursive flags, and passive cloud hints | No | `tests/integration/hook_evals.rs` |
| **Layer B** | Full hermetic stateful simulation (exclusively created tempdirs, typed root-contained `fixture_ops` with zero `/bin/sh -c`, real captured wire templates from `tests/fixtures/hooks/`, exact `hook_events` ID delta + empty stderr + physical cleanup/restore proofs across all 5 harnesses) | No | `tests/integration/hook_evals.rs` |
| **Layer C** | Plugin wiring, positive & negative tool-matcher routing (`Bash`/`Write`/`EnterWorktree`/`ExitWorktree`/`apply_patch`/MCP PR/`run_command` vs `Read`/`Edit`/`read_file`), and full 27-scenario Schema v2 corpus replay through real plugin configs & real `plugins/brot/opencode/brot.js` | No | `bitrot-sanitation-skill/tests/hooks.py` & `opencode.test.mjs` |
| **Layer D** | Separates `--mode synthetic-smoke` (installed `brot` binary + fixture templates) from `--mode live --execute-live` (real isolated harness capture shim comparing observed wire keys against `tests/fixtures/hooks/`) | Optional local | `evals/live_canary.py` |

### Level 2 — Skill Triggering & Fall-Through Evals (separate session)

Scenarios marked `"level2_handoff": true` document the exact per-step /
per-harness seams where deterministic hooks intentionally or structurally do not
capture an artifact (e.g. Antigravity missing command stdout on `PostToolUse`,
Muse lacking file-create flags, dynamic command substitutions `$(...)` and
unknown env `$VAR` expansions, cloud provisioning hints, and opaque wrapper scripts).

## Corpus Layout & Safety

- **`evals/corpus/regression/`** — 21 scrubbed Schema v2 scenarios covering
  captures, physical cleanup/restore proofs (including real `agy` `BROT506`
  escaping `.venv` symlink + `BROT504` unmerged overrides + `object-cleaned`
  chains), guard `off`/`warn`/`block` modes, `guard.enabled = false` master kill
  switch, per-rule `[guard.rules]`/`[recognize.rules]`/`[recognize.parse]`,
  all 38 built-in rules (`C101`–`C401`, `G101`–`G306`, `P101`–`P107`),
  user-defined `[[recognize.custom-rules]]` (`UC001`–`UC999`) &
  `[[guard.custom-rules]]` (`UG001`–`UG999`),
  harness-native tools (`EnterWorktree`/`ExitWorktree`, Codex `apply_patch`/MCP
  PR, OpenCode pre-stat & `location-shutdown`, Muse `shell`/bg), subagent
  ownership, SessionStart FYI, `/clear`, `resume`, `compact`, OpenCode fork,
  exact 1,048,576 vs 1,048,577 byte payload drain, and hard negatives.
- **`evals/corpus/holdout/`** — 6 independent scrubbed Schema v2 scenarios from
  Host B, scored separately from regression.
- **No arbitrary shell execution:** Scenarios declare typed `fixture_ops`
  strictly contained inside an exclusively created temporary root (zero
  `/bin/sh -c` materialization).

## Hermetic Scrubbing & Hygiene Gate

Every committed corpus scenario uses runtime placeholders (`{{HOME}}`,
`{{REPO}}`, `{{SCRATCH}}`, `{{OUTSIDE}}`, `{{EXCLUDED}}`, `{{DENY_DIR}}`) and
synthetic allow-listed identities (`dev`, `dev@example.invalid`, `acme/*`,
`northwind/*`). Enforced identically on decoded JSON keys and values by both
`evals/hygiene_check.py` (with regression suite `evals/test_hygiene.py`) and
`eval_corpus_hygiene_and_registry_gate` in Rust.

## Running the Evals

```sh
# 1. Rust Hygiene + RuleRegistry Gate + Layer A + Layer B (Unix only; `tests/integration/main.rs` gates `hook_evals` behind `#[cfg(unix)]`; 135 sims across 5 harnesses):
cargo test --test integration --locked -- hook_evals --nocapture

# 2. Standalone cross-platform Python hygiene check + synthetic privacy regression tests:
python3 evals/test_hygiene.py
python3 evals/hygiene_check.py evals/

# 3. Layer C plugin matcher routing + 27-scenario corpus replay (all 5 harnesses):
cargo build --locked --bin brot
BROT_BIN="$PWD/target/debug/brot" \
BROT_EVAL_CORPUS="$PWD/evals/corpus" \
BROT_FIXTURES="$PWD/tests/fixtures/hooks" \
PATH="$PWD/target/debug:$PATH" \
  python3 -I ../bitrot-sanitation-skill/tests/hooks.py
BROT_BIN="$PWD/target/debug/brot" \
BROT_EVAL_CORPUS="$PWD/evals/corpus" \
  node --test ../bitrot-sanitation-skill/tests/opencode.test.mjs

# 4. Layer D local canary:
python3 evals/live_canary.py --check
python3 evals/live_canary.py --mode synthetic-smoke --all
python3 evals/live_canary.py --mode live --harness claude-code --execute-live
```
