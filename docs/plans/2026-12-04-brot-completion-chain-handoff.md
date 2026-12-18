# `brot` & `bitrot-sanitation-skill` — Sequential Rex Completion Chain Handoff Ledger

This file is the **single living handoff ledger** for the 8-link sequential Antigravity (`agy --dangerously-skip-permissions`) Rex chain completing all remaining Track 1 closeout work and Track 2 Phase 2 features across `smorinlabs/bitrot-sanitation` (`brot`) and `smorinlabs/bitrot-sanitation-skill` (`L1 P20` → `L2 S01` → `L3 OPS` → `L4 P21` → `L5 P22` → `L6 P23` → `L7 P24` → `L8 S02`).

- **Canonical CLI Specs:** [requirements.md](../requirements.md), [design.md](../design.md), [hook-contract.md](../hook-contract.md)
- **Companion Skill Repo:** `smorinlabs/bitrot-sanitation-skill` (`/Users/stevemorin/c/bitrot-sanitation-skill`, `PUBLIC`, baseline `2c10ebdebe388da6389654d2796cc8ea19945e48` / `v0.1.1`; shipped `v0.2.0` at `f568a7590b6aba1e63c77af734385aafc0115d2c`)
- **CLI Trunk Index:** [PROJECTS.md](../../PROJECTS.md) (baseline `7ec74544f1e8fe631e84edeed7f3dcc63cbdde4e` / `v0.8.5`, `PRIVATE`; `v0.8.6` at `7ac07bbcea2fd19cbc0bbd7ea1ab93609a6b5695`; shipped `v0.9.0` at `7ae7f0f51cc0b6184ae1b3c1dd668e3c4f69ab32`)
- **Chain Rex Session Label:** `brot-completion-chain` *(each link opens as its own new Rex window/tab inside `brot-completion-chain` running `agy` with `--yolo` on a fresh worktree branched from `origin/main`)*
- **Chain Rex Session ID:** `session:01a244bc-4425-768f-8afb-e0fe55f9cc77` (`brot-completion-chain`) *(every downstream link reuses this exact `--session` ID)*
- **Owner Authorization (2026-12-04 & 2026-12-16 — Locked):**
  - **Q1.B:** Execute the full 8-link chain (Track 1 Closeout + Track 2 Phase 2 Features).
  - **Q2.A:** Launch every downstream link with `agy --yolo` via `session-spinoff` (`scripts/spinoff-plan`) in `session:01a244bc-4425-768f-8afb-e0fe55f9cc77`, each on a fresh worktree branched from `origin/main`, followed by `verify-launch` and 5–10 min Rex `watch` kickoff monitoring.
  - **Q3.A:** Link 3 (`OPS`) performs full local 5-harness plugin deployment (Claude Code + Antigravity install, Muse upgrade `0.1.0 → 0.1.2`, 5/5 live `brot doctor` verification) AND authorized local debris cleanup.
  - **Q6 (2026-12-16, superseding Q4/Q5):** Accepted empirically verified Codex (`0.172.0`) and Muse (`1.4.25`) bundle-hashing re-approval behavior in docs (keeping single-plugin layout and `HC-06a` hook text stability), authorized Muse `0.1.2` upgrade/re-approval and 5/5 live verification (Codex `0.1.2` already re-trusted by owner), authorized both Link 3 closeout PRs, and authorized launching Link 4 (`P21`).

---

## Chain Order & Live Status

| Step | Link | Repo | Status | Target Release | Branch / Worktree | PR | Merge Commit | Rex Window |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | **L1 `P20`** — CLI Closeout, Tracking Hygiene & Unstarted `SessionEnd` Fix | `bitrot-sanitation` | `done` | `v0.8.6` | `fix/p20-closeout-and-session-end` (`/Users/stevemorin/c/bitrot-sanitation-p20`) | [#37](https://github.com/smorinlabs/bitrot-sanitation/pull/37) | `7ac07bb` (`7ac07bbcea2fd19cbc0bbd7ea1ab93609a6b5695`) | `l1-brot-p20` (`window:01a244bc-4433-7b1b-8cd6-074f907f4652`) |
| 2 | **L2 `S01`** — Skill Docs Closeout, Compat Alignment & `v0.1.2` | `bitrot-sanitation-skill` | `done` | `v0.1.2` | `docs/s01-closeout-and-v012` (`/Users/stevemorin/c/bitrot-sanitation-skill-s01`) | [#14](https://github.com/smorinlabs/bitrot-sanitation-skill/pull/14) | `cf43812` (`cf43812d2b7e523ee1e41cf01cddd1c38aed946c`) | `l2-skill-s01` (`window:01a244d1-bb13-761a-8a63-e1513d5045df`) |
| 3 | **L3 `OPS`** — Live 5-Harness Deploy, Approval Persistence & Local Cleanup | Local Machine + `bitrot-sanitation` / `bitrot-sanitation-skill` closeout | `done` | — | `docs/close-v012-approval-persistence` (`/Users/stevemorin/c/bitrot-sanitation-skill-l3-closeout`) + `docs/l3-ops-closeout` (`/Users/stevemorin/c/bitrot-sanitation-l3-ops`) | [skill #15](https://github.com/smorinlabs/bitrot-sanitation-skill/pull/15) + [core #38](https://github.com/smorinlabs/bitrot-sanitation/pull/38) | `7932932` (skill) + `5b62620` (`5b6262044d0d1ab090277a35ce7eff03a929fafd`, core) | `l3-local-deploy-cleanup` (`window:01a244e0-ae41-7b0c-bd6f-338b14b8adcf`) |
| 4 | **L4 `P21`** — Post-Compaction Context (`SL-04`) & Capabilities Report (`DEP-08`/`DS-03`) | `bitrot-sanitation` | `done` | *(pre-`0.9.0`)* | `feat/p21-post-compact-capabilities` (`/Users/stevemorin/c/bitrot-sanitation-p21`) | [#39](https://github.com/smorinlabs/bitrot-sanitation/pull/39) | `b96ed79` (`b96ed7985aae020d6285035dda2aae36ea7b9e29`) | `l4-brot-p21` (`window:01a27dfb-3d62-7ecd-a373-aabd0cf4396f`) |
| 5 | **L5 `P22`** — Configurable Stored Cleanup Policy (`C-2`/`D-3`/`SK-17`/`SK-18`/`DEP-14`/`DEP-15`) | `bitrot-sanitation` | `done` | *(pre-`0.9.0`)* | `feat/p22-cleanup-policy` (`/Users/stevemorin/c/bitrot-sanitation-p22`) | [#40](https://github.com/smorinlabs/bitrot-sanitation/pull/40) | `0d9c33c` (`0d9c33c4769d5c50ee3332d085d55cfae704739f`) | `l5-brot-p22` (`window:01a27e11-3a91-749f-9d9d-79ddb806ef80`) |
| 6 | **L6 `P23`** — Selectable Soft-Delete Modes (`C-4`/`D-4`/`SK-21`/`SK-22`/`DEP-16`) | `bitrot-sanitation` | `done` | *(pre-`0.9.0`)* | `feat/p23-soft-delete-modes` (`/Users/stevemorin/c/bitrot-sanitation-p23`) | [#41](https://github.com/smorinlabs/bitrot-sanitation/pull/41) | `1689c6f` (`1689c6fa0ea267dd4f524e8039be4f738f340116`) | `l6-brot-p23` (`window:01a27e2c-9f00-7dd6-b732-d30631530a17`) |
| 7 | **L7 `P24`** — Pre-Tool Raw-Delete Guard (`FR-HOOK-16`/`Q-GUARD`/`DEP-10`/`OOS-3`) | `bitrot-sanitation` | `done` | `v0.9.0` | `feat/p24-pre-tool-guard` (`/Users/stevemorin/c/bitrot-sanitation-p24`) | [#42](https://github.com/smorinlabs/bitrot-sanitation/pull/42) | `7ae7f0f` (`7ae7f0f51cc0b6184ae1b3c1dd668e3c4f69ab32`, tag `v0.9.0`) | `l7-brot-p24` (`window:01a27e54-8478-7f36-bb4c-0300739333e5`) |
| 8 | **L8 `S02`** — Plugin `v0.2.0` Sync for Phase 2 Features | `bitrot-sanitation-skill` | `done` | `v0.2.0` | `feat/s02-v020-phase2-sync` (`/Users/stevemorin/c/bitrot-sanitation-skill-s02`) | [#16](https://github.com/smorinlabs/bitrot-sanitation-skill/pull/16) | `f568a75` (`f568a7590b6aba1e63c77af734385aafc0115d2c`, tag `v0.2.0`) | `l8-skill-s02` (`window:01a27e78-b940-7153-b20e-52bf97f0c5b1`) |

*(Optional future links `P25`/`S03` for `borg1`, or `P13` if `smorinlabs/bitrot-sanitation` is made `PUBLIC`, are outside this 8-link chain.)*

---

## Locked Cross-Chain Guardrails (Do Not Re-Litigate)

1. **`HC-06a` Hook Stability (Verified Boundary — L3 OPS 2026-12-04/2026-12-16):** Never modify existing hook command text in `smorinlabs/bitrot-sanitation-skill` without explicit owner approval and a `RELEASE-NOTES.md` callout (`tests/hooks.py` `stability` check enforces byte stability against the latest release tag).
   - **Pure `brot` CLI upgrades (`L4`–`L7`, `v0.8.6 → v0.9.0`):** `P21` (`post-compact` context re-injection) and `P24` (`pre-tool` raw-delete guard) execute inside **already-declared** hooks on Claude Code, Codex, Muse, and OpenCode without touching any file in `plugins/brot/`, so **zero Codex/Muse re-approval is needed** when upgrading the `brot` binary.
   - **Plugin bundle releases (`L8 S02`, `v0.2.0`):** Live verification on `v0.1.2` proved both Codex `0.172.0` (`trusted_content_hash`) and Muse `1.4.25` (`definition_hash` for any edit outside `version`/`description` in `.muse-plugin/plugin.json`, plus Git marketplace `generations/<ts>/source` upgrades requiring `remove` + `install` + `approve`) require re-trust/re-approval whenever a plugin release changes files under `plugins/brot/`. Therefore `L8 S02`'s `RELEASE-NOTES.md` **must** remind Codex users to re-trust in `/hooks` and Muse users to run `muse plugins marketplace update bitrot-sanitation-skill && muse plugins remove brot && muse plugins install brot@bitrot-sanitation-skill && muse plugins approve brot` (per DS-05).
   - Antigravity (`agy`) has no hash-pinned hook approval, so optionally adding Antigravity `PreToolUse` in `P24`/`S02` (if desired and `HOOK_CHANGE_FLAGGED=1` is noted for Antigravity only in `RELEASE-NOTES.md`) costs no Codex/Muse re-approval beyond the bundle update itself.
2. **Retired / Parked Scope (`P10`–`P13`):**
   - `P10` (cross-volume quarantine copy), `P11` (remote-branch deletion), and `P12` (hand-deleted worktrees with submodules) stay retired `[-]`.
   - `P13` (Muse PR reviews on `smorinlabs/bitrot-sanitation`) stays parked `[-]`; `smorinlabs/bitrot-sanitation` remains `PRIVATE`.
3. **No Unreviewed Commits on `main`:** Every change in both repositories lands via PR + `pr-merge-flow` (`merge` mode). Do not push commits directly to `main` after merge; instead pass the final merge SHA, tag, and PR URL forward in the next link's brief so the next `bitrot-sanitation` PR backfills this ledger.
4. **Main Checkouts Stay Clean During Development:** Always work in a fresh worktree (`../bitrot-sanitation-<slug>` or `../bitrot-sanitation-skill-<slug>`). Only fast-forward `/Users/stevemorin/c/bitrot-sanitation` or `/Users/stevemorin/c/bitrot-sanitation-skill` **after** the link's PR is confirmed `merged: true` on GitHub.
5. **Single Binary + Sync Rust Architecture:** Preserve `unsafe_code = "forbid"`, no `tokio` in the normal dependency tree (`just no-tokio`), MSRV 1.96, `rusqlite` `bundled`, and `tests/workspace_edges.rs` package boundaries (`core` depends only on its allow-list).

---

## Mandatory 6-Step Per-Link Execution & Handoff Protocol

Every agent in this chain executes these 6 steps strictly in order:

1. **Orient:**
   - Capture Rex IDs via `rex whoami --json` (confirm `session_id == session:01a244bc-4425-768f-8afb-e0fe55f9cc77`).
   - Read this living ledger (`docs/plans/2026-12-04-brot-completion-chain-handoff.md` in `/Users/stevemorin/c/bitrot-sanitation` or your worktree), the target repo's `PROJECTS.md` / `docs/design.md` / `docs/requirements.md` / `docs/hook-contract.md`.
   - Confirm you are on a fresh worktree branched from the latest `origin/main` matching the exact starting SHA passed in your brief (except Link 3 `OPS`, which runs local deploy/cleanup + opens targeted closeout PR(s) in fresh worktree(s)).
2. **Implement (TDD First):**
   - Write failing `TS` tests before `T` implementation tasks; flip `- [x]` checkboxes in `PROJECTS.md` as each lands.
   - Run the full verification gate:
     - For `smorinlabs/bitrot-sanitation`: `make check`, `just all`, and `just test-slow` (0 warnings, all tests + snapshots green).
     - For `smorinlabs/bitrot-sanitation-skill`: `just gen`, `just gen --check`, `BROT_FIXTURES=/Users/stevemorin/c/bitrot-sanitation/tests/fixtures/hooks just test`, `agy plugin validate ./plugins/brot`, and `muse plugins validate --json` (confirm 0 unintended hook text changes).
3. **Update Tracking & Handoff Ledger (Before Opening PR):**
   - For `bitrot-sanitation` links: backfill prior link(s)' merge SHAs / PR links / Rex window IDs in the **Chain Order & Live Status** table above, mark your project `[x]` in `PROJECTS.md`, mark your row `done` (with branch, worktree, Rex window ID, and PR link once opened), and append crisp **Handoff Notes** below (files/APIs changed, schema/contract deltas, verification evidence, and gotchas for the next link).
   - For `bitrot-sanitation-skill` links: pass your PR URL, merge SHA, tag, and Rex window ID forward in the next link's brief so the next `bitrot-sanitation` PR backfills this central ledger without pushing unreviewed commits to `main`.
4. **Open PR & Babysit to Merge (`pr-merge-flow`, `merge` mode):**
   - Push your branch and open a PR into `main` with a Conventional Commits title.
   - Run the **`pr-merge-flow`** skill in `merge` mode: wait for reviewer bots (CodeRabbit, Copilot, and Muse where active), triage/fix/reply/resolve every thread, confirm CI is green, and merge into `main`.
   - **Hard Stop Rule:** If an escalated architectural thread, unfixable red CI, hook-stability violation requiring owner re-approval, or unresolved owner decision blocks merge → **STOP**, record the exact blocker in this ledger and your chat summary, and **do NOT spawn the next link**.
5. **Cross-Repo Release & Local Binary Sync (After `merged: true`):**
   - For `bitrot-sanitation` links:
     - `git -C /Users/stevemorin/c/bitrot-sanitation fetch origin main && git -C /Users/stevemorin/c/bitrot-sanitation pull --ff-only`
     - If a release tag is scheduled for your link (`v0.8.6` on L1, `v0.9.0` on L7): `git -C /Users/stevemorin/c/bitrot-sanitation tag <tag> && git -C /Users/stevemorin/c/bitrot-sanitation push origin <tag>`
     - Reinstall local `brot`: `cargo install --path /Users/stevemorin/c/bitrot-sanitation --locked` and verify `brot --version`.
   - For `bitrot-sanitation-skill` links:
     - `git -C /Users/stevemorin/c/bitrot-sanitation-skill fetch origin main && git -C /Users/stevemorin/c/bitrot-sanitation-skill pull --ff-only`
     - Tag & push (`v0.1.2` on L2, `v0.2.0` on L8): `git -C /Users/stevemorin/c/bitrot-sanitation-skill tag <tag> && git -C /Users/stevemorin/c/bitrot-sanitation-skill push origin <tag>`.
6. **Spawn Next Link (`session-spinoff` with `agy --yolo`):**
   - Unless you are the final link (`L8 S02`):
     - Confirm `origin/main` includes your merge commit (`git fetch origin main`).
     - Invoke **`session-spinoff`** (`scripts/spinoff-plan`) with:
       - Agent: **`agy`** with **`--yolo`**
       - Placement: **`--session session:01a244bc-4425-768f-8afb-e0fe55f9cc77`** (`brot-completion-chain`), new tab label matching the table (`l2-skill-s01`, `l3-local-deploy-cleanup`, `l4-brot-p21`, etc.)
       - Fresh worktree branched from `origin/main` (for repo links)
       - Self-contained first-prompt brief quoting: exact link ID/repo/scope, starting `origin/main` SHA (+ companion repo SHA/tag), your completed handoff notes/gotchas/merge SHA/window ID, exact `CHAIN_SESSION_ID` (`session:01a244bc-4425-768f-8afb-e0fe55f9cc77`), and explicit next-link handoff instructions.
     - Run `verify-launch` and monitor kickoff in Rex (`watch` cycles for 5–10 minutes) until the downstream `agy` agent is actively working without trust/permission blockers.

---

## Detailed Link Specifications & Handoff Log

### Step 1 — `L1 P20`: CLI Closeout, Tracking Hygiene & Unstarted `SessionEnd` Fix (`smorinlabs/bitrot-sanitation`, `v0.8.6`)
- **Rex Window:** `l1-brot-p20` (`window:01a244bc-4433-7b1b-8cd6-074f907f4652`) inside `brot-completion-chain` (`session:01a244bc-4425-768f-8afb-e0fe55f9cc77`)
- **Branch / Worktree:** `fix/p20-closeout-and-session-end` (`/Users/stevemorin/c/bitrot-sanitation-p20`)
- **Scope:**
  1. Seed this living chain handoff ledger (`docs/plans/2026-12-04-brot-completion-chain-handoff.md`).
  2. Fix Claude Code `--resume`/`--fork-session` unstarted `SessionEnd` bug (TDD first: `P20-TS01` / `P20-TS02`): when `EventKind::SessionEnd` arrives for a `session_id` not yet in `sessions`, do NOT create an ended `unknown` session row — record `hook_events` as `ignored` (`IgnoreReason::UnstartedSession`) with `session_id = NULL`, leaving `sessions` untouched while keeping normal `SessionEnd` behavior for existing sessions.
  3. Reconcile `PROJECTS.md` (`P18a` Faster CI, `P18` `/clear` links kept, `P19` Antigravity support retroactively recorded, `P20` this closeout, `P21`–`P24` scoped for Track 2) and refresh `docs/design.md` §18 (`V2`, `V4`, `V5`, `V9`).
  4. Resolve T4 Q5: add superseded banner to `/Users/stevemorin/c/prompts/T3-output/requirements.md`.
  5. Bump version `0.8.5 → 0.8.6`, verify (`make check`, `just all`, `just test-slow`), merge via `pr-merge-flow`, tag `v0.8.6`, reinstall `~/.cargo/bin/brot`, and spawn Link 2 (`S01`).
- **What Landed:**
  - **Unstarted `SessionEnd` Fix (`crates/core/src/hook/event.rs`, `crates/core/src/hook/dispatch.rs`, `crates/core/src/service/hook.rs`, `tests/hook_dispatch.rs`, `tests/cli_hook.rs`, `tests/hook_bench.rs`, `docs/hook-contract.md`, `tests/fixtures/hooks/claude-code/README.md`, `docs/design.md`):**
    - Added `IgnoreReason::UnstartedSession` and `Applied.ignored: Option<IgnoreReason>`; updated `handle()` to persist `HookOutcome::Ignored` with `session_id = None` (and no `hook.log` noise since `needs_log() == false`) when a dispatcher returns `ignored: Some(...)`.
    - Updated `HookHandler::apply` for `EventKind::SessionEnd` so a `SessionEnd` for an unseen `(harness, session_id)` leaves `sessions` untouched instead of auto-creating an ended `unknown` session row, while already-registered sessions still revive (if `presumed-dead`), stamp `last_event_at`, and end cleanly (keeping the first end reason on repeats).
    - Updated `tests/hook_bench.rs` so `session-start` creates `t-{i}` before `session-end` benchmarks ending those real sessions.
    - Added TDD coverage: `p20_ts01_unstarted_session_end_is_ignored_without_creating_a_session`, `p20_ts02_session_end_still_ends_already_registered_sessions`, `p20_unstarted_session_end_fixture_is_ignored_without_creating_a_session` (binary integration test on `SessionEnd.unstarted.json`), and unit test `a_dispatcher_ignoring_an_event_records_ignored_without_logging`.
  - **Tracking, Verification & Local T4 Q5 Hygiene (`PROJECTS.md`, `docs/design.md`, `docs/plans/2026-12-04-brot-completion-chain-handoff.md`, `/Users/stevemorin/c/prompts/T3-output/requirements.md`):**
    - Seeded this living handoff ledger with locked `Chain Rex Session ID` (`session:01a244bc-4425-768f-8afb-e0fe55f9cc77`).
    - Reconciled `PROJECTS.md`: disambiguated `Faster CI` as `P18a` `[x]` (keeping `P18` for `/clear` continuation links), retroactively recorded `P19` `[x]` (Antigravity `agy` support, PR #31 `39c8fcc`), recorded `P20` `[x]`, and fully scoped `P21`–`P24` `[ ]` with TDD `TS` and `T` tasks.
    - Refreshed `docs/design.md` §10.3 & §18: closed `V2`, `V4`, and `V5`; empirically verified `V9` for Antigravity (`agy` `run_command` allocates a TTY on stdin and sets `ANTIGRAVITY_CONVERSATION_ID`, proving `context::resolve` picks `agent` and confirming the skill must pass `--yes`).
    - Added superseded banner to local non-git `/Users/stevemorin/c/prompts/T3-output/requirements.md` (T4 Q5).
  - **Version Bump (`Cargo.toml`, `crates/cli/Cargo.toml`, `Cargo.lock`):** bumped workspace version `0.8.5 → 0.8.6`.
- **Verification Evidence:**
  - `make check` (`toolchain ok`), `just all` (`fmt-check`, `clippy -- -D warnings`, `check`, **1,197/1,197** nextest tests across 72 binaries, doctests, `cargo deny`, `no-tokio`), and `just test-slow` (**143/143** slow tests including `hook_bench` latency budget and `clean_pipeline` PTY tests) all green (**1,340/1,340** total tests passing).
  - **Shipped:** PR #37 (`https://github.com/smorinlabs/bitrot-sanitation/pull/37`) merged at `7ac07bbcea2fd19cbc0bbd7ea1ab93609a6b5695`, tagged `v0.8.6`, `/Users/stevemorin/c/bitrot-sanitation` fast-forwarded, and `/Users/stevemorin/.cargo/bin/brot` reinstalled (`brot --version` = `brot 0.8.6`).
- **Notes & Gotchas for Downstream Links (`L2 S01` & `L4`–`L7`):**
  - **Antigravity (`agy`) PTY + `mise` test-runner gotchas (for Links 4–7 in `bitrot-sanitation`):**
    1. `tests/clean_paste.rs` spawns `bash -i` / `zsh -i`; inside `agy`'s `run_command` (which allocates a controlling PTY `/dev/tty`), `cargo nextest` puts tests in separate process groups so interactive shells hit `SIGTTOU` and time out unless `/dev/tty` is detached (`python3 -c 'import subprocess, sys; sys.exit(subprocess.call(["sh", "-c", "make check && just all"], start_new_session=True))'`).
    2. `tests/clean_pipeline.rs` slow PTY tests override `HOME` to a temp dir and invoke `python3`; on this Mac, `python3` resolves via a `mise` shim that prompts for config trust unless `MISE_DATA_DIR`, `MISE_STATE_DIR`, and `MISE_CONFIG_DIR` are preserved (`MISE_DATA_DIR="$HOME/.local/share/mise" MISE_STATE_DIR="$HOME/.local/state/mise" MISE_CONFIG_DIR="$HOME/.config/mise" just test-slow`).
  - **Cross-repo fixture replay compatibility (for Link 2 `S01`):** `bitrot-sanitation-skill/tests/hooks.py` checks `row[2] != "error"`, so `SessionEnd.unstarted.json` recording `outcome = 'ignored'` passes all 74 fixture replays cleanly!
  - **README line number note (for Link 2 `S01`):** The stale `"Not yet tested in a live Codex session."` callout in `/Users/stevemorin/c/bitrot-sanitation-skill/README.md` is at **lines 48–51** (not lines 238–241).

### Step 2 — `L2 S01`: Skill Docs Closeout, Compat Alignment & `v0.1.2` (`smorinlabs/bitrot-sanitation-skill`, `v0.1.2`)
- **Rex Window:** `l2-skill-s01` (`window:01a244d1-bb13-761a-8a63-e1513d5045df`)
- **Branch / Worktree:** `docs/s01-closeout-and-v012` (`/Users/stevemorin/c/bitrot-sanitation-skill-s01`)
- **Shipped:** PR #14 (`https://github.com/smorinlabs/bitrot-sanitation-skill/pull/14`) merged at `cf43812d2b7e523ee1e41cf01cddd1c38aed946c`, tagged `v0.1.2`, `/Users/stevemorin/c/bitrot-sanitation-skill` fast-forwarded.
- **What Landed:**
  - Tightened `plugins/brot/compat.toml` to `brot = ">=0.8.5, <0.9.0"`, removed stale Codex caveat from `README.md`, documented OQ-02 naming deviation, updated `RELEASE-NOTES.md` (PR #11 Antigravity + `v0.1.2` `**Hooks: unchanged.**`), updated live `[U]` items in `docs/design.md` (leaving §3.3 & §8 item 2 for Link 3), bumped version to `0.1.2` with ZERO hook text changes (`ok stability`, `ok replay (74 payloads)` against `brot 0.8.6`, 7/7 OpenCode tests, `agy plugin validate ./plugins/brot` 0 errors, `muse plugins validate --json ./plugins/brot` `valid: true`, `claude plugin validate ./plugins/brot` 0 errors).
  - **Note for `L8 S02`:** `bitrot-sanitation-skill/justfile` uses `just gen-check` (not `just gen --check`).

### Step 3 — `L3 OPS`: Live 5-Harness Deploy, Approval Persistence & Local Debris Cleanup (Local Machine + Closeout PRs)
- **Rex Window:** `l3-local-deploy-cleanup` (`window:01a244e0-ae41-7b0c-bd6f-338b14b8adcf`)
- **Closeout PRs:**
  - **PR A (`smorinlabs/bitrot-sanitation-skill`):** [#15](https://github.com/smorinlabs/bitrot-sanitation-skill/pull/15) merged at `7932932b50811824eb9ba10a947e31bcfd41c763` (`docs/close-v012-approval-persistence`, `/Users/stevemorin/c/bitrot-sanitation-skill-l3-closeout`; `/Users/stevemorin/c/bitrot-sanitation-skill` fast-forwarded to `7932932`). Closed `docs/design.md` §3.3 & §8 item 2 and updated `README.md` with verified Codex/Muse re-approval behavior and `brot doctor` tokens.
  - **PR B (`smorinlabs/bitrot-sanitation`):** [#38](https://github.com/smorinlabs/bitrot-sanitation/pull/38) merged at `5b6262044d0d1ab090277a35ce7eff03a929fafd` (`docs/l3-ops-closeout`, `/Users/stevemorin/c/bitrot-sanitation-l3-ops`).
- **What Landed — 5/5 Live Verification (`brot 0.8.6`, plugin `0.1.2`, verified 2026-12-16):**
  - `claude-code`: marketplace added & `brot@bitrot-sanitation-skill` `0.1.2` installed — `brot doctor`: `declared, trusted`, `24h: 420 events, 0 errors`, `plugin 0.1.2`.
  - `codex`: marketplace upgraded & cache refreshed to `0.1.2` — `brot doctor`: `declared, trust unknown`, `24h: 1181 events, 1 error` (1 intentional `BROT201` from a > 1 MiB tool payload hitting `brot`'s stdin cap), `plugin 0.1.2`.
  - `muse`: upgraded `0.1.0 -> 0.1.2` via `muse plugins marketplace update bitrot-sanitation-skill && muse plugins remove brot && muse plugins install brot@bitrot-sanitation-skill && muse plugins approve brot` (authorized under `Q6`) — `brot doctor`: `declared, trusted` (`approval recorded for 8 of 8 brot hooks`), `24h: 6 events, 0 errors`, `plugin 0.1.2`.
  - `opencode`: symlinks `~/.config/opencode/plugins/brot.js` & `~/.config/opencode/skills/brot` verified pointing at `/Users/stevemorin/c/bitrot-sanitation-skill` (`0.1.2`) — `brot doctor`: `declared, no consent step`, `24h: 1 event, 0 errors`.
  - `antigravity`: installed to `~/.gemini/config/plugins/brot` (`0.1.2`) — `brot doctor`: `declared, no consent step`, `24h: 2299 events, 0 errors`, `plugin 0.1.2` (`attribution: working, 11 resolved, 4112 hook events`).
- **Empirical `HC-06a` Approval-Persistence Findings (2026-12-04, owner-accepted in `Q6` 2026-12-16):**
  - **Codex (`codex-cli 0.172.0`):** records `trusted_hash` + `trusted_content_hash` (bundle fingerprint) per hook in `~/.codex/config.toml`; upgrading `0.1.1 -> 0.1.2` (6 files / 7 lines under `plugins/brot/`, zero hook changes) invalidated all 7/7 hooks (`Hooks need review 7 hooks are new or changed.`) until re-trusted in `/hooks`.
  - **Muse (`1.4.25`):** isolated XDG bisection proved `.muse-plugin/plugin.json` `version`/`description`-only edits keep 8/8 `trusted_enabled` on `muse plugins update brot`, while any other file edit under `plugins/brot/` (`compat.toml`, `skills/brot/SKILL.md`, `opencode/brot.js`, `hooks/antigravity-hooks.json`, or adding a file) changes every hook's `definition_hash` to `modified` (observed on exact tags `v0.1.0 -> v0.1.1 -> v0.1.2`). Git marketplace upgrades also create `generations/<ts>/source`, requiring `remove` + `install` + `approve`.
  - **Preserved guarantee:** Pure `brot` CLI upgrades (`L4`–`L7`, `v0.8.6 -> v0.9.0`) touch zero files under `plugins/brot/` and still require zero Codex/Muse re-approval.
- **Authorized Local Debris Cleanup Receipt (`Q3.A`, completed 2026-12-04):**
  - Validated and cleaned `obj_1..obj_7` via `brot object clean` (`brot object list --all` = `no objects in scope`; `brot doctor` reports `obj_1..obj_7` `stored=cleaned computed=cleaned ok`).
  - Removed 2 stale worktrees (`/Users/stevemorin/c/bitrot-sanitation-d1-source-hook` PR #19 merged; `/Users/stevemorin/c/bitrot-sanitation-muse-claude-action` PR #6 closed), deleted 3 non-chain local branches via `git branch -d` (`docs/d1-source-hook`, `feat/muse-claude-action`, `test/muse-review-acceptance`), and pruned stale remote tracking refs.
  - Removed all 7 listed temp folders/files (`/Users/stevemorin/c/bitrot-sanitation-p05-lanes`, `/Users/stevemorin/c/bitrot-sanitation-reviews-tmp`, `/Users/stevemorin/brot-check-codex`, `/Users/stevemorin/brot-check-muse`, `/Users/stevemorin/brot-check-opencode`, `/Users/stevemorin/brot-p17-capture`, `/Users/stevemorin/Desktop/brot-claude-payloads.jsonl`).
  - Terminated 5 Nov-13/Nov-14 zombie `bitrot-sanitation-*` Codex broker + `app-server` process trees (`66770/66793`, `69195/69205`, `69222/69253`, `83032/83065`, `87499/87530` and all children exited cleanly).
  - Closed 2 retired Rex windows (`T3-brot-reqs` -> `p02-core-registry` `window:01a1d74d-f797-725d-86b2-eb49f96614f7`; `T4-bitrot-skill` `window:01a1d08b-b818-70ab-b22f-1fab186038af`), preserving `Window ce0b350e` (`window:01a242b0-61aa-7101-ab9e-25a8ce0b350e`).
- **Notes for Downstream Links (`L4 P21`–`L8 S02`):**
  - Separate non-chain worktree `/Users/stevemorin/c/bitrot-sanitation-p25` (`feat/p25-ignored-nested-repos`) exists on this machine — leave it untouched.
  - Keep Link 1's Antigravity PTY (`start_new_session=True`) and `mise` env-var test-runner gotchas in mind for `L4`–`L7`.
  - `L8 S02` (`v0.2.0`) must include Codex `/hooks` and Muse `remove`/`install`/`approve` instructions in `RELEASE-NOTES.md` per DS-05 (and consider expanding `tests/hooks.py` stability notes/checks for non-hook `plugins/brot/` changes).

### Step 4 — `L4 P21`: Post-Compaction Context (`SL-04`) & Machine-Readable Capabilities (`DEP-08`/`DS-03`) (`smorinlabs/bitrot-sanitation`)
- **Rex Window:** `l4-brot-p21` (`window:01a27dfb-3d62-7ecd-a373-aabd0cf4396f`) inside `brot-completion-chain` (`session:01a244bc-4425-768f-8afb-e0fe55f9cc77`)
- **Branch / Worktree:** `feat/p21-post-compact-capabilities` (`/Users/stevemorin/c/bitrot-sanitation-p21`)
- **Scope:** See `PROJECTS.md` `P21` (`P21-TS01`..`P21-TS04`, `P21-T01`..`P21-T03`). Emit bounded post-compaction context on `brot hook <h> post-compact` (`SL-04`, zero hook text changes) and add machine-readable `schema_version` + `capabilities` fields to `brot --version -o json` (`DEP-08`/`DS-03`).
- **What Landed:**
  - **Post-Compaction Context (`crates/core/src/service/fyi.rs`, `crates/core/src/service/hook.rs`, `crates/core/src/hook/output.rs`, `crates/core/src/hook/opencode.rs`, `crates/cli/src/commands.rs`):**
    - Added `fyi::MAX_LINES` (25), `PostCompactFyi`, and `post_compact_fyi()` sharing D-21 scope lookup (`scope_inputs`) and `cleared_since` with `session_fyi()`. Renders up to three non-empty sections (`Tracked objects`, `Cleared since this session last saw them`, `Open blockers` with `agent` before `checked`) within the exact 25-line / 4,096-byte / 200-char / control+bidi sanitization bounds.
    - Added `HookOutput::PostCompactContext(String)` and `output::is_post_compact()` emitting `{"hookSpecificOutput":{"hookEventName":"PostCompact","additionalContext":"..."}}` for Claude Code, Codex, and Muse, and `{"context":"..."}` for OpenCode (added `"post-compact"` to `opencode::EVENTS` accepting `/data/sessionID` or `/sessionID`); empty stdout when nothing to report.
    - Dispatched `EventKind::Compacted` in `HookHandler::apply`: stamps `last_event_at` and (on render success) `last_fyi_at`, never reads `evaluate.triggers` or starts a background refresh (`NFR-2`), and fails open on read/render errors by skipping context + `last_fyi_at` while committing `last_event_at` (`outcome = ok`, code-only `"the post-compact context was skipped"` in `hook.log`).
  - **Machine-Readable Capabilities & Schema Version (`crates/cli/src/lib.rs`, `src/lib.rs`, `src/sqlite.rs`):**
    - Made `sqlite::latest_version()` `const fn` (`6`) as the single source of truth for `BUILD_INFO.schema_version`.
    - Added `pub const CAPABILITIES: &[&str] = &["post-compact-context"]` in `crates/cli/src/lib.rs` and extended `BuildInfo` with additive `schema_version` and `capabilities` fields (`brot --version -o json` emits `{"version","commit","built","schema_version","capabilities"}`; table and `-o name` outputs unchanged).
  - **Tests, Snapshots & Docs (`tests/cli/main.rs`, `tests/cli_hook.rs`, `tests/hook_context.rs`, `tests/hook_adapters.rs`, `crates/cli/src/lib.rs`, `docs/hook-contract.md`, `docs/design.md`, `PROJECTS.md`, this ledger):**
    - Added TDD coverage for `P21-TS01`..`P21-TS04` plus `insta` snapshots (`version_json`, `post_compact_context_text`, `post_compact_context_envelopes`, `stdout_post_compact_context`) and refreshed help snapshots.
    - Updated `docs/hook-contract.md` (§2, §4), `docs/design.md` (§10, §12.1, §15, §16), `PROJECTS.md` (`P21` `[x]`), and backfilled L3 Core PR #38 (`5b62620`) above.
- **Verification Evidence:**
  - `make check` (`toolchain ok`), `just all` (`fmt-check`, `clippy -- -D warnings`, `check`, **1,205/1,205** nextest tests, doctests, `cargo deny`, `no-tokio`), `just test-slow` (**143/143** slow tests; **1,348/1,348** total passing), `just msrv` (Rust 1.96), and companion skill `tests/hooks.py` (`ok replay (74 payloads)`, `ok stability`).
  - Verified `brot --version -o json` emits valid JSON with `"schema_version":6` and `"capabilities":["post-compact-context"]`.
- **Notes & Gotchas for Downstream Links (`L5 P22`–`L8 S02`):**
  - **Adding Phase 2 capabilities (`L5 P22`, `L6 P23`, `L7 P24`):** Append each milestone's capability token (`"cleanup-policy"`, `"soft-delete-modes"`, `"pre-tool-guard"`) directly to `pub const CAPABILITIES` in `crates/cli/src/lib.rs` and update the `version_json` snapshot (`crates/cli/src/snapshots/bitrot_sanitation_cli__tests__version_json.snap`) and `tests/cli/main.rs` assertion.
  - **Schema bumps (`L6 P23` if adding archive metadata):** Keep `src/sqlite.rs` `pub const fn latest_version() -> usize` in sync with `migrations()`; `BUILD_INFO.schema_version` reads it automatically.
  - **Ledger backfill owed by `L5 P22`:** Backfill L4's final PR URL and merge SHA (passed in L5's brief) in the Chain Order & Live Status table above.
  - **OpenCode `post-compact` (`L8 S02`):** `brot hook opencode post-compact` now accepts both `{"data":{"sessionID":"..."}}` and `{"sessionID":"..."}` and returns `{"context":"..."}`; `opencode/brot.js` can forward compaction events if desired in `v0.2.0`.
  - Keep L1's Antigravity PTY (`start_new_session=True`) and `mise` env-var test-runner gotchas in mind, and leave `/Users/stevemorin/c/bitrot-sanitation-p25` untouched.

### Step 5 — `L5 P22`: Configurable Stored Cleanup Policy (`C-2`/`D-3`/`SK-17`/`SK-18`/`DEP-14`/`DEP-15`) (`smorinlabs/bitrot-sanitation`)
- **Rex Window:** `l5-brot-p22` (`window:01a27e11-3a91-749f-9d9d-79ddb806ef80`) inside `brot-completion-chain` (`session:01a244bc-4425-768f-8afb-e0fe55f9cc77`)
- **Branch / Worktree:** `feat/p22-cleanup-policy` (`/Users/stevemorin/c/bitrot-sanitation-p22`)
- **Scope:** See `PROJECTS.md` `P22` (`P22-TS01`..`P22-TS05`, `P22-T01`..`P22-T04`). Layered `[clean] policy` (`confirm-each`, `confirm-batch`, `auto-low-risk`, `auto`, `direct`), project-layer loosening guard (`BROT203`), risk classification (`low`/`soft-risk`/`hard-stop`) in clean plans (`DEP-15`), `brot config view [--show-origin]` / `validate` policy visibility, and enforcement in `brot object clean`.
- **What Landed:**
  - **Config & Layer Safety (`crates/core/src/config.rs`):**
    - Added `CleanPolicy` (`ConfirmEach < ConfirmBatch < AutoLowRisk < Auto < Direct`, default `Auto`), `CleanConfig`, `Config.clean`, and `Config.origin_layers`.
    - Parsed `[clean] policy` with `BROT203` on invalid values/types/unknown keys and strict anti-loosening guard for `Layer::Project` (`parsed > config.clean.policy` -> `BROT203`), while allowing project-layer tightening.
  - **Risk Classification & Policy Evaluation (`crates/core/src/clean/model.rs`, `crates/core/src/clean/policy.rs`, `crates/core/src/clean/plan_view.rs`):**
    - Added `RiskClass` (`low`, `soft-risk`, `hard-stop`), `RefusalKey::risk_class(stale_entry)`, `RiskClass::for_error`, `policy::classify_plan`, and `policy::evaluate`.
    - Extended `PlanView` and `CleanResult` with `effective_policy` and `risk_class`, `CleanReport` with `effective_policy`, `RefusalView` with `risk_class`, and `plan_view::lines` with `  policy: ...`, `  risk: ...`, and `[risk_class]` on refusal lines.
  - **Enforcement & Config Inspection (`crates/core/src/service/clean.rs`, `crates/core/src/service/clean/pipeline.rs`, `crates/cli/src/clean.rs`, `crates/cli/src/config.rs`, `crates/cli/src/commands.rs`, `crates/cli/src/render.rs`, `crates/cli/src/lib.rs`):**
    - Enforced all 5 policies in `object_clean` stage 9 (including single-prompt interactive batch confirmation for `confirm-batch`, single-object restriction on `agent-requested` under `confirm-each`, `soft-risk` gating under `auto-low-risk`, promptless execution under `direct`, and absolute preservation of `hard-stop` refusals across all policies); recorded `policy` and `risk_class` in `action_log` `clean` detail JSON.
    - Added `brot config view [--show-origin]` and `brot config validate` (matching design §12.1 / R5.7 / R5.8), dispatched before opening the SQLite store.
    - Appended `"cleanup-policy"` to `CAPABILITIES` in `crates/cli/src/lib.rs` (`["post-compact-context", "cleanup-policy"]`).
  - **Tests, Snapshots & Docs (`tests/clean_policy.rs`, `tests/config.rs`, `tests/cli/main.rs`, `crates/core/src/config.rs`, `crates/core/src/clean/policy.rs`, `crates/core/src/clean/plan_view.rs`, `crates/core/src/service/clean/tests.rs`, `crates/cli/src/config.rs`, `docs/design.md`, `docs/requirements.md`, `PROJECTS.md`, this ledger):**
    - Added TDD coverage for `P22-TS01`..`P22-TS05` plus 4 new `config view` snapshots (`config_view_defaults_{table,json}`, `config_view_layered_{table,json}`) and updated `top_level_help_snapshot`, `version_json`, and `cloud_clean`.
    - Backfilled L4 PR #39 (`b96ed7985aae020d6285035dda2aae36ea7b9e29`) above.
- **Verification Evidence:**
  - `make check` (`toolchain ok`), `just all` (`fmt-check`, `clippy -- -D warnings`, `check`, **1,217/1,217** nextest tests, doctests, `cargo deny`, `no-tokio`), `just test-slow` (**143/143** slow tests; **1,360/1,360** total passing), `just msrv` (Rust 1.96), and companion skill `tests/hooks.py` (`ok replay (74 payloads)`, `ok stability`).
  - Verified `brot --version -o json` emits valid JSON with `"schema_version":6` and `"capabilities":["post-compact-context","cleanup-policy"]`, `brot config view --show-origin -o json` reports effective policy, layer source, origin path, and safety defaults, and `brot object clean --dry-run -o json` includes `effective_policy` and `risk_class`.
- **Notes & Gotchas for Downstream Links (`L6 P23`–`L8 S02`):**
  - **Adding `P23` soft-delete modes (`L6 P23`):** When adding `Archive`, `BackupRef`, and `Close` to `DeleteMode` and `clean::mode::resolve`, check `clean::policy::classify_plan` — soft-delete modes (`quarantine`, `trash`, `archive`, `backup-ref`, `close`) are reversible (`low` risk when all checks pass), while `DeleteMode::Hard` (`Effect::Unlink` / hard worktree or branch delete) stays `soft-risk`. Also update `brot config view` snapshots only if new config keys/defaults are added (`delete.mode-by-type` already serializes any `DeleteMode` variant via `#[serde(rename_all = "kebab-case")]`!).
  - **Adding Phase 2 capabilities (`L6 P23`, `L7 P24`):** Append `"soft-delete-modes"` (L6) and `"pre-tool-guard"` (L7) to `pub const CAPABILITIES` in `crates/cli/src/lib.rs` and update `version_json` snapshot + `tests/cli/main.rs`.
  - **Ledger backfill owed by `L6 P23`:** Backfill L5's final PR URL and merge SHA (passed in L6's brief) in the Chain Order & Live Status table above.
  - **Skill v0.2.0 (`L8 S02`):** Agents can inspect policy via `brot config view -o json` (`config.clean.policy` and `config.origins["clean.policy"].{layer,path}`) and read per-object `effective_policy` and `risk_class` from `brot object clean --dry-run -o json`; when `confirm-each`, `confirm-batch`, or `auto-low-risk` (`soft-risk`) requires user approval, the skill shows the `--dry-run` plan, gets human confirmation, and runs with `--on-behalf-of user --yes` (one object at a time under `confirm-each`, batch allowed under `confirm-batch`).
  - Keep L1's Antigravity PTY (`start_new_session=True`) and `mise` env-var test-runner gotchas in mind, and leave `/Users/stevemorin/c/bitrot-sanitation-p25` untouched.

### Step 6 — `L6 P23`: Selectable Soft-Delete Modes (`C-4`/`D-4`/`SK-21`/`SK-22`/`DEP-16`) (`smorinlabs/bitrot-sanitation`)
- **Rex Window:** `l6-brot-p23` (`window:01a27e2c-9f00-7dd6-b732-d30631530a17`) inside `brot-completion-chain` (`session:01a244bc-4425-768f-8afb-e0fe55f9cc77`)
- **Branch / Worktree:** `feat/p23-soft-delete-modes` (`/Users/stevemorin/c/bitrot-sanitation-p23`)
- **Scope:** See `PROJECTS.md` `P23` (`P23-TS01`..`P23-TS05`, `P23-T01`..`P23-T04`). Add selectable soft-delete modes beyond local files: worktree `archive` (HEAD backup ref + staged/unstaged diff patches + untracked files/symlinks bundle in central quarantine) & `hard`, local-branch `backup-ref` & `hard`, PR `close` keeping remote head branch, and `brot object restore` support for archived worktrees and backed-up local branches.
- **What Landed:**
  - **Modes, Config & Policy (`crates/core/src/config.rs`, `crates/core/src/clean/mode.rs`, `crates/core/src/clean/policy.rs`, `crates/cli/src/commands.rs`, `crates/cli/src/lib.rs`):**
    - Extended `DeleteMode` and CLI `ModeArg` with `Archive` (`archive`), `BackupRef` (`backup-ref`), and `Close` (`close`).
    - Validated `[delete.mode-by-type]` strictly per object type (`file`/`directory`: `quarantine`/`trash`/`hard`; `worktree`: `archive`/`hard`; `branch`: `backup-ref`/`hard`; `pr`: `close`), keeping top-level `delete.mode` scoped to file/directory modes, rejecting invalid type/mode pairs (`BROT201` flag / `BROT203` config), disallowing `hard` in project configs (`BROT203`), and allowing soft modes per type in project configs.
    - Updated `clean::mode::resolve` with `remote_branch` handling (remote branches ignore local `[delete.mode-by-type].branch` and reject explicit `--mode` with `BROT201`); verified soft modes classify as `low` risk while `hard` classifies as `soft-risk`.
    - Appended `"soft-delete-modes"` to `CAPABILITIES` in `crates/cli/src/lib.rs` (`["post-compact-context", "cleanup-policy", "soft-delete-modes"]`).
  - **Schema Migration 7 (`src/migrations/007_soft_delete_modes.sql`, `src/sqlite.rs`):**
    - Widened `clean_claims.mode` CHECK constraint to include `'archive'`, `'backup-ref'`, and `'close'` via table rebuild with `PRAGMA foreign_key_check`; bumped `sqlite::latest_version()` to `7` (`ROWS_FIT_FROM` stays `1`; `BUILD_INFO.schema_version` automatically reports `7`).
  - **Worktree `archive` & Restore (`crates/core/src/clean/effects/worktree_archive.rs`, `crates/core/src/clean/effects/worktree.rs`, `crates/core/src/clean/git/removal.rs`, `crates/core/src/clean/quarantine/capture.rs`, `crates/core/src/ports.rs`, `src/fs.rs`, `crates/core/src/fakes/fs.rs`, `crates/core/src/service/quarantine.rs`, `crates/core/src/clean/recovery.rs`):**
    - Added safe handle-relative `create_file_mode_at` and `symlink_at` methods on `FsMutPort` (`rustix::fs::symlinkat`, zero `unsafe`).
    - Added `Effect::GitWorktreeArchive` capturing `manifest.json`, `staged.patch`, `unstaged.patch`, and `untracked/` regular files (preserving executable bits) + symlinks inside the central quarantine attempt directory alongside `refs/brot/backup/<id>/<k>`, ending `quarantined` (`held`); best-effort discards the archive attempt if `GitWorktreeRemove` releases before removal; preserves P05 default worktree removal when no worktree mode is configured.
    - Implemented `brot object restore <id>` for `held` worktree archives: verifies quarantine identity, refuses `BROT507` if target path is occupied or parent missing, runs `git worktree add`, restores private refs, reapplies `staged.patch` (`--index --binary`), `unstaged.patch` (`--binary`), and untracked files/symlinks, transitions DB state to `Restored`/`Active`, and removes the archive directory.
    - Added `ClaimKind::WorktreeArchive` crash recovery rules.
  - **Local-Branch `backup-ref`/`hard` & Restore + PR `close` (`crates/core/src/clean/git/branch.rs`, `crates/core/src/clean/effects/branch.rs`, `crates/core/src/clean/forge.rs`, `crates/core/src/clean/effects/pr.rs`, `crates/core/src/service/quarantine.rs`, `crates/core/src/service/clean.rs`, `crates/core/src/service/clean/pipeline.rs`, `crates/core/src/clean/plan_view.rs`, `src/adapters.rs`, `crates/core/src/fakes/clean.rs`):**
    - Made `Effect::GitBranchDeleteLocal.backup_ref` optional (`Some` in `backup-ref` default mode, `None` with `EffectStarted` marker + `ClaimKind::LocalBranchHard` recovery in `hard` mode).
    - Implemented `brot object restore <id>` for local branches cleaned with `backup-ref`: reads only the newest non-released `Action::Clean`, verifies the retained backup ref at exact SHA (`BROT509`), refuses `BROT507` if `refs/heads/<name>` already exists, atomically recreates the branch ref via `update-ref --stdin`, and transitions the object back to `Active`.
    - Added `ForgeEffects::pr_info` (`gh pr view --json state,headRefName`), kept `gh pr close -- <url>` strictly without `--delete-branch`, and recorded `preserved_branch` in `PlanView`, effect details, and `action_log`.
  - **Tests, Snapshots & Docs (`tests/clean_soft_delete_modes.rs`, `tests/migrations.rs`, `tests/db.rs`, `tests/db_sqlite.rs`, `tests/cli_doctor.rs`, `tests/cli/main.rs`, `tests/clean_branch.rs`, `crates/core/src/clean/recovery/tests.rs`, `docs/design.md`, `docs/requirements.md`, `PROJECTS.md`, this ledger):**
    - Added TDD coverage for `P23-TS01`..`P23-TS05`, Migration 7 upgrade & schema snapshot tests, and recovery tests for `WorktreeArchive` and `LocalBranchHard`.
    - Backfilled L5 PR #40 (`0d9c33c4769d5c50ee3332d085d55cfae704739f`) above.
- **Verification Evidence:**
  - `make check` (`toolchain ok`), `just all` (`fmt-check`, `clippy -- -D warnings`, `check`, **1,225/1,225** nextest tests, doctests, `cargo deny`, `no-tokio`), `just test-slow` (**144/144** slow tests; **1,369/1,369** total passing), `just msrv` (Rust 1.96), and companion skill `tests/hooks.py` (`ok replay (74 payloads)`, `ok stability`).
  - Verified `./target/debug/brot --version -o json` emits `{"version":"0.8.6",...,"schema_version":7,"capabilities":["post-compact-context","cleanup-policy","soft-delete-modes"]}` and ran a real-git scratch E2E cycle archiving/restoring a dirty linked worktree and deleting/restoring a local branch via `brot object restore`.
- **Notes & Gotchas for Downstream Links (`L7 P24` & `L8 S02`):**
  - **Schema version is now `7`:** `sqlite::latest_version() == 7` (Migration 7 widened `clean_claims.mode`). If `P24` needs no DB schema change, keep `schema_version == 7` and append `"pre-tool-guard"` to `CAPABILITIES` in `crates/cli/src/lib.rs` (updating `version_json` snapshot and `tests/cli/main.rs`).
  - **Release `v0.9.0` on `L7 P24`:** `L6 P23` intentionally did NOT bump the crate version or tag a release (`0.8.6` stays until `L7 P24` bumps to `0.9.0` and cuts tag `v0.9.0`).
  - **Ledger backfill owed by `L7 P24`:** Backfill L6's final PR URL and merge SHA (passed in L7's brief) in the Chain Order & Live Status table above.
  - **Skill v0.2.0 (`L8 S02`):** Document selectable modes (`worktree`: `archive`/`hard`, local `branch`: `backup-ref`/`hard`, `pr`: `close` keeping branch), `brot object restore <id>` support for archived worktrees and backed-up local branches (`BROT507` on occupied target/existing branch), and `preserved_branch` in PR clean JSON output.
  - Keep L1's Antigravity PTY (`start_new_session=True`) and `mise` env-var test-runner gotchas in mind, and leave `/Users/stevemorin/c/bitrot-sanitation-p25` untouched.

### Step 7 — `L7 P24`: Pre-Tool Raw-Delete Guard (`FR-HOOK-16`/`Q-GUARD`/`DEP-10`/`OOS-3`, `v0.9.0`) (`smorinlabs/bitrot-sanitation`)
- **Rex Window:** `l7-brot-p24` (`window:01a27e54-8478-7f36-bb4c-0300739333e5`) inside `brot-completion-chain` (`session:01a244bc-4425-768f-8afb-e0fe55f9cc77`)
- **Branch / Worktree:** `feat/p24-pre-tool-guard` (`/Users/stevemorin/c/bitrot-sanitation-p24`)
- **Scope:** See `PROJECTS.md` `P24` (`P24-TS01`..`P24-TS05`, `P24-T01`..`P24-T04`). Implement configurable pre-tool raw-delete guard (`[guard] mode = "off" | "warn" | "block"`, default `"off"`, project-layer tampering guard `BROT203`) inside already-declared `brot hook <h> pre-tool` within the 100 ms p95 budget (zero Codex/Muse re-approval!), plus Antigravity `PreToolUse` JSON decision envelope support. Bump to `v0.9.0`, merge via `pr-merge-flow`, tag `v0.9.0`, reinstall `~/.cargo/bin/brot`, and spawn Link 8 (`S02`).
- **What Landed:**
  - **Config & CLI Introspection (`crates/core/src/config.rs`, `crates/cli/src/config.rs`, `crates/cli/src/lib.rs`):**
    - Added `GuardMode` (`Off < Warn < Block`, default `Off`), `GuardConfig`, `Config.guard`, and `apply_guard` rejecting invalid values/unknown keys (`BROT203`) and project-layer weakening (`parsed < config.guard.mode` -> `BROT203`) while allowing project-layer tightening (`off -> warn -> block`).
    - Exposed `[guard]` (`guard.mode` with origin/layer) in `brot config view [--show-origin]` and additive `effective_guard_mode` + `guard_mode_layer` in `brot config validate`; refreshed all 4 `config_view_*` snapshots.
    - Appended `"pre-tool-guard"` to `CAPABILITIES` in `crates/cli/src/lib.rs` (`["post-compact-context", "cleanup-policy", "soft-delete-modes", "pre-tool-guard"]`), keeping `schema_version == 7`, and bumped workspace version `0.8.6 -> 0.9.0` (`Cargo.toml`, `crates/cli/Cargo.toml`, `Cargo.lock`).
  - **Pre-Tool Adapters & Harness Output Envelopes (`crates/core/src/hook/{event,json,claude_code,codex,muse,opencode,antigravity,output,dispatch}.rs`, `crates/cli/src/commands.rs`):**
    - Added `EventKind::PreToolUse { command, cwd }`, `IgnoreReason::GuardDisabled`, and `"pre-tool"` across all 5 harnesses (mapping CLI `"pre-tool"` -> payload `"PreToolUse"` so already-declared Claude Code, Codex, Muse, and OpenCode hooks work with zero hook text change per `HC-06a`).
    - Added `HookOutput::PreToolWarn(String)` and `HookOutput::PreToolBlock(String)`:
      - Claude Code / Codex / Muse `warn`: `{"hookSpecificOutput":{"additionalContext":"...","hookEventName":"PreToolUse"}}` (deliberately omits `permissionDecision` so `warn` never auto-approves); `block`: `{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"..."}}`.
      - OpenCode `warn`: `{"context":"...","decision":"warn","reason":"..."}`; `block`: `{"decision":"deny","reason":"..."}`.
      - Antigravity strict protojson: `{}` on `off`/safe/fail-open, `{"decision":"allow","reason":"..."}` on `warn`, `{"decision":"deny","reason":"..."}` on `block`.
  - **Pure Raw-Delete Detector, Deny-List Ancestor Check & Hook Guard (`crates/core/src/recognize/delete.rs`, `crates/core/src/recognize/mod.rs`, `crates/core/src/clean/deny.rs`, `crates/core/src/service/guard.rs`, `crates/core/src/service/hook.rs`, `src/hook.rs`):**
    - Added pure `recognize_deletes` (no I/O, spawns, or network) recognizing `rm`/`rmdir`/`unlink`, `git worktree remove`, `git branch -d/-D/--delete` (skipping `-r`/`--remotes`), and `gh pr close` (`-R`/`--repo`/`-c`), handling wrappers, `cd`/`pushd`, subshells, and `sh -c`, while ignoring benign commands (`ls`, `git status`, `brot object clean`, quoted/echo text).
    - Added `DenyList::matches_target(path, recursive, fs)` so recursive deletes targeting ancestor directories (e.g. `rm -rf ~/.local`) catch protected descendants.
    - Added `service::guard` (`prepare` in `gather()` outside tx using local ports only + `origin` remote URL parsing with zero network calls; `match_store` in `apply()` matching outstanding tracked objects while ignoring `cleaned`/`gone` and non-tracked files inside tracked worktrees; `render_message` sanitizing control/bidi chars and capping at <= 1,024 bytes). Fast path (`GuardMode::Off` or benign command) performs zero external spawns and zero store scans; config/DB errors fail open with exit 0 and code-only `hook.log`.
  - **Tests, Snapshots & Docs (`crates/core/src/recognize/tests.rs`, `tests/{config,hook_adapters,hook_context,hook_dispatch,cli_hook,hook_bench,hook_no_commands,cli/main}.rs`, `docs/hook-contract.md`, `docs/design.md`, `docs/requirements.md`, `PROJECTS.md`, this ledger):**
    - Added full TDD coverage for `P24-TS01`..`P24-TS05`, verified `tests/hook_no_commands.rs` (including `crates/core/src/service/guard.rs`) and `tests/traceability.rs`, updated `insta` snapshots, and backfilled L6 PR #41 (`1689c6fa0ea267dd4f524e8039be4f738f340116`) above.
- **Verification Evidence:**
  - `make check` (`toolchain ok`), `just all` (`fmt-check`, `clippy -- -D warnings`, `check`, **1,233/1,233** nextest tests, doctests, `cargo deny`, `no-tokio`), `just test-slow` (**144/144** slow tests; **1,377/1,377** total passing), `just msrv` (Rust 1.96), and companion skill `tests/hooks.py` (`ok replay (74 payloads)`, `ok stability`).
  - `tests/hook_bench.rs` (`slow`, debug build, 200 runs/case, macOS arm64): `pre-tool Bash ls (benign, guard=block)` p50 5.3 ms / **p95 6.3 ms** / max 10.1 ms; `pre-tool Bash rm -rf tracked (guard=block)` p50 6.2 ms / **p95 7.5 ms** / max 10.5 ms; `pre-tool Bash git branch -D (guard=block)` p50 16.0 ms / **p95 18.5 ms** / max 24.4 ms — all well under the 100 ms p95 budget.
  - Verified `./target/debug/brot --version -o json` prints `"version":"0.9.0"`, `"schema_version":7`, and `"capabilities":["post-compact-context","cleanup-policy","soft-delete-modes","pre-tool-guard"]`; verified manual scratch E2E of `brot hook claude-code pre-tool` and `brot hook antigravity pre-tool` in `off`, `warn`, and `block` modes.
  - **Shipped:** PR #42 (`https://github.com/smorinlabs/bitrot-sanitation/pull/42`) merged at `7ae7f0f51cc0b6184ae1b3c1dd668e3c4f69ab32`, tagged `v0.9.0`, `/Users/stevemorin/c/bitrot-sanitation` fast-forwarded, and `/Users/stevemorin/.cargo/bin/brot` reinstalled (`brot 0.9.0`).
- **Notes & Gotchas for Link 8 (`L8 S02`):**
  - **Skill v0.2.0 (`L8 S02`) interfaces across Phase 2 (`L4`–`L7`, `brot v0.9.0`):**
    1. `brot --version -o json` emits `version: "0.9.0"`, `schema_version: 7`, `capabilities: ["post-compact-context", "cleanup-policy", "soft-delete-modes", "pre-tool-guard"]`.
    2. `post-compact` (`P21`): already wired on Claude Code/Codex/Muse (`HC-06a` zero hook text change); OpenCode accepts `brot hook opencode post-compact` with `{"data":{"sessionID":"..."}}` or `{"sessionID":"..."}` and returns `{"context":"..."}`.
    3. `[clean] policy` (`P22`): `brot config view [--show-origin] -o json` (`clean.policy`, `guard.mode`, `origins`) and `brot config validate -o json`; `brot object clean --dry-run -o json` returns `effective_policy` and `risk_class` (`low`, `soft-risk`, `hard-stop`).
    4. Soft-delete modes (`P23`): `worktree` (`archive` | `hard`), local `branch` (`backup-ref` | `hard`), `pr` (`close` keeping remote branch + `preserved_branch` in JSON), and `brot object restore <id>` for archived worktrees and backed-up local branches (`BROT507` if path occupied or branch exists).
    5. Pre-tool guard (`P24`): `[guard] mode = "off" | "warn" | "block"` (default `"off"`, project config may tighten, never weaken). Claude Code, Codex, and Muse already invoke `brot hook <h> pre-tool` (keep byte-identical per `HC-06a`). OpenCode `opencode/brot.js` currently invokes `brot("pre-tool", e, false)` fire-and-forget — in `S02`, `brot.js` can await stdout and throw `new Error(parsed.reason)` on `decision === "deny"` or forward `parsed.context` on `decision === "warn"` (remember `tool.execute.before` also passes `directory: ctx.location.directory` if available, though `brot` already falls back to `input.workdir`). Antigravity optionally supports `PreToolUse` (`brot hook antigravity pre-tool` with matcher `run_command`) returning strict protojson (`{}` / `{"decision":"allow","reason":"..."}` / `{"decision":"deny","reason":"..."}`); if added, flag Antigravity-only hook change in `RELEASE-NOTES.md` and run `HOOK_CHANGE_FLAGGED=1` only if `tests/hooks.py` checks Antigravity hooks.
  - **`bitrot-sanitation-skill/justfile`:** uses `just gen-check` (not `just gen --check`).
  - **DS-05 mandatory `RELEASE-NOTES.md` callout:** remind Codex users to re-trust in `/hooks` and Muse users to run `muse plugins marketplace update bitrot-sanitation-skill && muse plugins remove brot && muse plugins install brot@bitrot-sanitation-skill && muse plugins approve brot`.
  - **Final ledger backfill PR owed by `L8 S02`:** after merging & tagging `v0.2.0` in `bitrot-sanitation-skill`, open the final ledger backfill PR in `smorinlabs/bitrot-sanitation` backfilling L7's PR URL, merge SHA, and `v0.9.0` tag plus L8's PR URL, merge SHA, `v0.2.0` tag, and window ID, marking all 8 links `done`.

### Step 8 — `L8 S02`: Plugin `v0.2.0` Sync for Phase 2 Features (`smorinlabs/bitrot-sanitation-skill`, `v0.2.0`) — **CHAIN COMPLETE**
- **Rex Window:** `l8-skill-s02` (`window:01a27e78-b940-7153-b20e-52bf97f0c5b1`) inside `brot-completion-chain` (`session:01a244bc-4425-768f-8afb-e0fe55f9cc77`)
- **Branch / Worktree:** `feat/s02-v020-phase2-sync` (`/Users/stevemorin/c/bitrot-sanitation-skill-s02`)
- **Shipped:** PR #16 (`https://github.com/smorinlabs/bitrot-sanitation-skill/pull/16`) merged at `f568a7590b6aba1e63c77af734385aafc0115d2c`, tagged `v0.2.0`, `/Users/stevemorin/c/bitrot-sanitation-skill` fast-forwarded.
- **What Landed:**
  - **Compat, Version Bump & Generated Manifests (`plugins/brot/compat.toml`, `pyproject.toml`, `uv.lock`, `harness.toml`, `plugins/brot/plugin.meta.toml`, `plugins/brot/.muse-plugin/plugin.json`, generated manifests):**
    - Raised `plugins/brot/compat.toml` to `brot = ">=0.9.0, <0.10.0"`, bumped plugin/marketplace versions `0.1.2 → 0.2.0`, and ran `just gen` / `just gen-check`.
  - **Hooks & OpenCode Module (`plugins/brot/hooks/antigravity-hooks.json`, `plugins/brot/hooks.json`, `plugins/brot/opencode/brot.js`, `tests/hooks.py`, `tests/opencode.test.mjs`, `.github/workflows/ci.yml`):**
    - Kept Claude Code (`hooks/hooks.json`), Codex (`hooks/codex-hooks.json`), and Muse (`.muse-plugin/plugin.json` `capabilities.hooks`) **100% byte-identical** to `v0.1.2` (`HC-06a`).
    - Wired Antigravity `PreToolUse` (matcher `run_command` → `brot hook antigravity pre-tool` with missing-`brot` `{}` fallback) and updated `tests/hooks.py` structure + fixture replay validation (flagged via `hook-change` label and `RELEASE-NOTES.md` per DS-05). Fixed `.github/workflows/ci.yml` to also trigger on `pull_request` `labeled`/`unlabeled` events so `hook-change` is honored immediately.
    - Updated `plugins/brot/opencode/brot.js` (`tool.execute.before` passes `directory`, awaits `pre-tool` stdout, throws `Error(reason)` on `decision === "deny"`, queues `context`/`reason` without clobbering on `decision === "warn"`, and fails open on empty/non-JSON/errors; `session.compaction.ended` forwards to `brot hook opencode post-compact` and injects returned context) and expanded `tests/opencode.test.mjs` to 11 unit tests.
  - **Skill, References & Docs (`plugins/brot/skills/brot/SKILL.md`, `references/{cleanup,blockers,registration,degraded-modes}.md`, `docs/skills/brot.md`, `docs/design.md`, `docs/requirements.md`, `README.md`, `RELEASE-NOTES.md`):**
    - Synced all Phase 2 features (`brot --version -o json` capabilities discovery, `post-compact` context re-injection, `[clean] policy` + `brot config view/validate` + `--dry-run` `effective_policy`/`risk_class` + `--on-behalf-of user --yes` confirmation rules, `[delete.mode-by-type]` + `brot object restore <id>` for archived worktrees and backed-up local branches + PR `close` `preserved_branch`, and `[guard] mode` raw-delete guard).
    - Included mandatory `DS-05` upgrade & re-approval callout in `RELEASE-NOTES.md` (Codex `/hooks` re-trust + Muse `marketplace update && remove && install && approve` + `brot doctor --fix` v6→v7 migration reminder).
- **Verification Evidence:**
  - `just gen` and `just gen-check` clean; post-tag `BROT_FIXTURES=/Users/stevemorin/c/bitrot-sanitation/tests/fixtures/hooks just test` (without `HOOK_CHANGE_FLAGGED`): `ok text`, `ok antigravity`, `ok versions`, `ok missing brot`, `ok stability`, `ok replay (75 payloads)` against `brot 0.9.0`, and **11/11** OpenCode tests passing.
  - `HC-06a` check verified Claude Code, Codex, and Muse hook definitions 100% byte-identical to `v0.1.2`.
  - `agy plugin validate --json ./plugins/brot` (0 errors), `muse plugins validate --json ./plugins/brot` (`valid: true`, 8 hooks), `claude plugin validate ./plugins/brot` (0 errors), `skillsmith verify ./plugins/brot/skills/brot --json` (`pass`, 0 errors, 0 warnings), and throwaway `brot doctor -o json` confirmed OpenCode `brot.js` and Antigravity `hooks.json` (`0.2.0`, 4 events including `pre-tool`) detected as `declared`.
- **Chain Completion:** All 8 sequential links (`L1 P20` → `L2 S01` → `L3 OPS` → `L4 P21` → `L5 P22` → `L6 P23` → `L7 P24` → `L8 S02`) are `done`, shipping **`brot v0.9.0`** (`7ae7f0f`) and **`bitrot-sanitation-skill v0.2.0`** (`f568a75`). Local 5-harness plugin refresh and `brot doctor` verification complete Link 8.
- **Post-Chain Standalone Work (`P25`):** Ignored & reversible nested repositories (`feat/p25-ignored-nested-repos`, owner decisions `D-F`/`D-G`/`D-H` of 2026-12-15) was implemented in parallel and rebased onto `main` after `P31`, appending `"ignored-nested-repositories"` to `brot --version -o json` `capabilities` and integrating with `P22` (`soft-risk`, `confirm-batch`) and `P23`/`P28` (worktree default `archive` mode). See `PROJECTS.md` `P25`.
