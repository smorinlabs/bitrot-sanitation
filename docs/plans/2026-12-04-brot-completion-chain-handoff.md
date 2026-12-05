# `brot` & `bitrot-sanitation-skill` — Sequential Rex Completion Chain Handoff Ledger

This file is the **single living handoff ledger** for the 8-link sequential Antigravity (`agy --dangerously-skip-permissions`) Rex chain completing all remaining Track 1 closeout work and Track 2 Phase 2 features across `smorinlabs/bitrot-sanitation` (`brot`) and `smorinlabs/bitrot-sanitation-skill` (`L1 P20` → `L2 S01` → `L3 OPS` → `L4 P21` → `L5 P22` → `L6 P23` → `L7 P24` → `L8 S02`).

- **Canonical CLI Specs:** [requirements.md](../requirements.md), [design.md](../design.md), [hook-contract.md](../hook-contract.md)
- **Companion Skill Repo:** `smorinlabs/bitrot-sanitation-skill` (`/Users/stevemorin/c/bitrot-sanitation-skill`, `PUBLIC`, baseline `2c10ebdebe388da6389654d2796cc8ea19945e48` / `v0.1.1`)
- **CLI Trunk Index:** [PROJECTS.md](../../PROJECTS.md) (baseline `7ec74544f1e8fe631e84edeed7f3dcc63cbdde4e` / `v0.8.5`, `PRIVATE`)
- **Chain Rex Session Label:** `brot-completion-chain` *(each link opens as its own new Rex window/tab inside `brot-completion-chain` running `agy` with `--yolo` on a fresh worktree branched from `origin/main`)*
- **Chain Rex Session ID:** `session:01a244bc-4425-768f-8afb-e0fe55f9cc77` (`brot-completion-chain`) *(every downstream link reuses this exact `--session` ID)*
- **Owner Authorization (2026-12-04 — Locked):**
  - **Q1.B:** Execute the full 8-link chain (Track 1 Closeout + Track 2 Phase 2 Features).
  - **Q2.A:** Launch every downstream link with `agy --yolo` via `session-spinoff` (`scripts/spinoff-plan`) in `session:01a244bc-4425-768f-8afb-e0fe55f9cc77`, each on a fresh worktree branched from `origin/main`, followed by `verify-launch` and 5–10 min Rex `watch` kickoff monitoring.
  - **Q3.A:** Link 3 (`OPS`) performs full local 5-harness plugin deployment (Claude Code + Antigravity install, Muse upgrade `0.1.0 → 0.1.2`, 5/5 live `brot doctor` verification) AND authorized local debris cleanup.

---

## Chain Order & Live Status

| Step | Link | Repo | Status | Target Release | Branch / Worktree | PR | Merge Commit | Rex Window |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | **L1 `P20`** — CLI Closeout, Tracking Hygiene & Unstarted `SessionEnd` Fix | `bitrot-sanitation` | `done` | `v0.8.6` | `fix/p20-closeout-and-session-end` (`/Users/stevemorin/c/bitrot-sanitation-p20`) | *(pending backfill)* | *(pending merge)* | `l1-brot-p20` (`window:01a244bc-4433-7b1b-8cd6-074f907f4652`) |
| 2 | **L2 `S01`** — Skill Docs Closeout, Compat Alignment & `v0.1.2` | `bitrot-sanitation-skill` | `pending` | `v0.1.2` | `docs/s01-closeout-and-v012` (`/Users/stevemorin/c/bitrot-sanitation-skill-s01`) | *(pending)* | *(pending)* | `l2-skill-s01` |
| 3 | **L3 `OPS`** — Live 5-Harness Deploy, Approval Persistence & Local Cleanup | Local Machine + `bitrot-sanitation` / `bitrot-sanitation-skill` closeout | `pending` | — | Local checkouts + closeout PR worktree(s) | *(pending)* | *(pending)* | `l3-local-deploy-cleanup` |
| 4 | **L4 `P21`** — Post-Compaction Context (`SL-04`) & Capabilities Report (`DEP-08`/`DS-03`) | `bitrot-sanitation` | `pending` | *(pre-`0.9.0`)* | `feat/p21-post-compact-capabilities` (`/Users/stevemorin/c/bitrot-sanitation-p21`) | *(pending)* | *(pending)* | `l4-brot-p21` |
| 5 | **L5 `P22`** — Configurable Stored Cleanup Policy (`C-2`/`D-3`/`SK-17`/`SK-18`/`DEP-14`/`DEP-15`) | `bitrot-sanitation` | `pending` | *(pre-`0.9.0`)* | `feat/p22-cleanup-policy` (`/Users/stevemorin/c/bitrot-sanitation-p22`) | *(pending)* | *(pending)* | `l5-brot-p22` |
| 6 | **L6 `P23`** — Selectable Soft-Delete Modes (`C-4`/`D-4`/`SK-21`/`SK-22`/`DEP-16`) | `bitrot-sanitation` | `pending` | *(pre-`0.9.0`)* | `feat/p23-soft-delete-modes` (`/Users/stevemorin/c/bitrot-sanitation-p23`) | *(pending)* | *(pending)* | `l6-brot-p23` |
| 7 | **L7 `P24`** — Pre-Tool Raw-Delete Guard (`FR-HOOK-16`/`Q-GUARD`/`DEP-10`/`OOS-3`) | `bitrot-sanitation` | `pending` | `v0.9.0` | `feat/p24-pre-tool-guard` (`/Users/stevemorin/c/bitrot-sanitation-p24`) | *(pending)* | *(pending)* | `l7-brot-p24` |
| 8 | **L8 `S02`** — Plugin `v0.2.0` Sync for Phase 2 Features | `bitrot-sanitation-skill` | `pending` | `v0.2.0` | `feat/s02-v020-phase2-sync` (`/Users/stevemorin/c/bitrot-sanitation-skill-s02`) | *(pending)* | *(pending)* | `l8-skill-s02` |

*(Optional future links `P25`/`S03` for `borg1`, or `P13` if `smorinlabs/bitrot-sanitation` is made `PUBLIC`, are outside this 8-link chain.)*

---

## Locked Cross-Chain Guardrails (Do Not Re-Litigate)

1. **`HC-06a` Hook Stability:** Never modify existing hook command text in `smorinlabs/bitrot-sanitation-skill` without explicit owner approval and a `RELEASE-NOTES.md` callout (`tests/hooks.py` `stability` check enforces byte stability against the latest release tag).
   - **Important:** `P21` (`post-compact` context re-injection) and `P24` (`pre-tool` raw-delete guard) execute inside **already-declared** hooks on Claude Code, Codex, Muse, and OpenCode, so **zero Codex/Muse re-approval is needed**.
   - Antigravity (`agy`) has no hash-pinned hook approval, so optionally adding Antigravity `PreToolUse` in `P24`/`S02` (if desired and `HOOK_CHANGE_FLAGGED=1` is noted for Antigravity only in `RELEASE-NOTES.md`) costs no Codex/Muse re-approval.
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
- **Notes & Gotchas for Downstream Links (`L2 S01` & `L4`–`L7`):**
  - **Antigravity (`agy`) PTY + `mise` test-runner gotchas (for Links 4–7 in `bitrot-sanitation`):**
    1. `tests/clean_paste.rs` spawns `bash -i` / `zsh -i`; inside `agy`'s `run_command` (which allocates a controlling PTY `/dev/tty`), `cargo nextest` puts tests in separate process groups so interactive shells hit `SIGTTOU` and time out unless `/dev/tty` is detached (`python3 -c 'import subprocess, sys; sys.exit(subprocess.call(["sh", "-c", "make check && just all"], start_new_session=True))'`).
    2. `tests/clean_pipeline.rs` slow PTY tests override `HOME` to a temp dir and invoke `python3`; on this Mac, `python3` resolves via a `mise` shim that prompts for config trust unless `MISE_DATA_DIR`, `MISE_STATE_DIR`, and `MISE_CONFIG_DIR` are preserved (`MISE_DATA_DIR="$HOME/.local/share/mise" MISE_STATE_DIR="$HOME/.local/state/mise" MISE_CONFIG_DIR="$HOME/.config/mise" just test-slow`).
  - **Cross-repo fixture replay compatibility (for Link 2 `S01`):** `bitrot-sanitation-skill/tests/hooks.py` checks `row[2] != "error"`, so `SessionEnd.unstarted.json` recording `outcome = 'ignored'` passes all 74 fixture replays cleanly!
  - **README line number note (for Link 2 `S01`):** The stale `"Not yet tested in a live Codex session."` callout in `/Users/stevemorin/c/bitrot-sanitation-skill/README.md` is at **lines 48–51** (not lines 238–241).

### Step 2 — `L2 S01`: Skill Docs Closeout, Compat Alignment & `v0.1.2` (`smorinlabs/bitrot-sanitation-skill`, `v0.1.2`)
- **Target Branch / Worktree:** `docs/s01-closeout-and-v012` (`/Users/stevemorin/c/bitrot-sanitation-skill-s01`)
- **Target Rex Tab:** `l2-skill-s01`
- **Scope:**
  1. **T4 Q1:** Add OQ-02 home-5 naming-deviation note (`bitrot-sanitation-skill` vs `<purpose>-harness`) to `README.md`.
  2. Remove stale `"Not yet tested in a live Codex session."` callout from `README.md`.
  3. Update `RELEASE-NOTES.md`: document Antigravity (`agy`) support (PR #11) and add `v0.1.2` release notes (`**Hooks: unchanged.**`).
  4. Reconcile `plugins/brot/compat.toml`: tighten to `brot = ">=0.8.5, <0.9.0"` (Antigravity + `/clear` `clearedFrom` floor, compatible with `0.8.6`).
  5. Update verified `[U]` items in `docs/design.md` (Muse `MUSE_SESSION_ID` verified live 2026-11-23; Codex live session verified; leave §8 #2 version-bump approval-persistence check for Link 3 to verify and close).
  6. Bump plugin/marketplace version to `0.1.2` (`harness.toml`, `plugins/brot/plugin.meta.toml`, `.muse-plugin/plugin.json`), run `just gen`, `just gen --check`, `BROT_FIXTURES=/Users/stevemorin/c/bitrot-sanitation/tests/fixtures/hooks just test`, `agy plugin validate ./plugins/brot`, `muse plugins validate --json` (confirm 0 hook text changes!).
  7. Open PR, babysit & merge via `pr-merge-flow` (`merge` mode), fast-forward `/Users/stevemorin/c/bitrot-sanitation-skill`, tag & push `v0.1.2`, then spawn Link 3 (`OPS`).

### Step 3 — `L3 OPS`: Live 5-Harness Deploy, Approval Persistence & Local Debris Cleanup (Local Machine + Closeout PRs)
- **Target Rex Tab:** `l3-local-deploy-cleanup`
- **Owner Authorization (Q3.A — Locked):**
  1. **5-Harness Plugin Deployment & Live Verification:**
     - Install `brot` plugin on Claude Code (`claude plugin marketplace add smorinlabs/bitrot-sanitation-skill && claude plugin install brot@bitrot-sanitation-skill` — or update marketplace if already added).
     - Install `brot` plugin on Antigravity (`agy plugin install /Users/stevemorin/c/bitrot-sanitation-skill/plugins/brot`).
     - Upgrade Muse `brot` plugin `0.1.0 → 0.1.2` and verify existing 8/8 hook approvals survive the version-only bump (proving `HC-06a` and closing `bitrot-sanitation-skill/docs/design.md` §8 #2!).
     - Refresh Codex plugin cache to `0.1.2` (confirming 7/7 hook trust entries survive without re-trusting) and verify OpenCode symlinks point at `0.1.2`.
     - Run 1 live session per harness (Claude Code, Codex, Muse, OpenCode, Antigravity) — also checking interactive shell-tool stdin TTY (`test -t 0`) where feasible for `docs/design.md` §18 `V9` — and confirm `brot doctor` shows **5/5 harnesses declared + firing + 0 errors**.
  2. **Authorized Local Debris Cleanup (Q3.A):**
     - Clean live `brot.db` test objects (`obj_1..obj_7`) through `brot` itself (`brot object clean` / `mark-cleaned`; verify `brot object list --all` is clean).
     - Remove 2 stale worktrees: `/Users/stevemorin/c/bitrot-sanitation-d1-source-hook` (PR #19 merged) and `/Users/stevemorin/c/bitrot-sanitation-muse-claude-action` (PR #6 closed), plus prune merged branches (7 in `bitrot-sanitation`, 2 in `bitrot-sanitation-skill`) after verifying each is merged/closed.
     - Remove 7 listed temp folders/files: `/Users/stevemorin/c/bitrot-sanitation-p05-lanes`, `/Users/stevemorin/c/bitrot-sanitation-reviews-tmp`, `/Users/stevemorin/brot-check-codex`, `/Users/stevemorin/brot-check-muse`, `/Users/stevemorin/brot-check-opencode`, `/Users/stevemorin/brot-p17-capture`, `/Users/stevemorin/Desktop/brot-claude-payloads.jsonl` (skip cleanly if already absent).
     - Stop 6 Nov-14 zombie Codex `app-server` PIDs (`87530`, `69205`, `83065`, `69253` — verify command line matches deleted `bitrot-sanitation-*` review worktrees before `kill`).
     - Close retired Rex panes/windows: `T3-brot-reqs` (`p02-core-registry`, `window:01a1d74d-f797-725d-86b2-eb49f96614f7` — do NOT close `Window ce0b350e` if still open) and `T4-bitrot-skill` (`window:01a1d08b-b818-70ab-b22f-1fab186038af`).
  3. **Closeout PR(s) & Spawn Link 4 (`P21`):**
     - Open a small docs PR in `bitrot-sanitation-skill` closing `docs/design.md` §8 #2 with the observed Muse/Codex version-bump approval-persistence evidence (merge via `pr-merge-flow`).
     - Open a small docs PR in `bitrot-sanitation` backfilling Link 1 (`P20`), Link 2 (`S01`), and Link 3 (`OPS`) results into this ledger (and updating `V9` in `docs/design.md` if verified across harnesses), merge via `pr-merge-flow`, fast-forward `/Users/stevemorin/c/bitrot-sanitation`, and spawn **Link 4 (`P21`)**.

### Step 4 — `L4 P21`: Post-Compaction Context (`SL-04`) & Machine-Readable Capabilities (`DEP-08`/`DS-03`) (`smorinlabs/bitrot-sanitation`)
- **Target Branch / Worktree:** `feat/p21-post-compact-capabilities` (`/Users/stevemorin/c/bitrot-sanitation-p21`)
- **Target Rex Tab:** `l4-brot-p21`
- **Scope:** See `PROJECTS.md` `P21` (`P21-TS01`..`P21-TS04`, `P21-T01`..`P21-T03`). Emit bounded post-compaction context on `brot hook <h> post-compact` (`SL-04`, zero hook text changes) and add machine-readable `schema_version` + `capabilities` fields to `brot --version -o json` (`DEP-08`/`DS-03`).

### Step 5 — `L5 P22`: Configurable Stored Cleanup Policy (`C-2`/`D-3`/`SK-17`/`SK-18`/`DEP-14`/`DEP-15`) (`smorinlabs/bitrot-sanitation`)
- **Target Branch / Worktree:** `feat/p22-cleanup-policy` (`/Users/stevemorin/c/bitrot-sanitation-p22`)
- **Target Rex Tab:** `l5-brot-p22`
- **Scope:** See `PROJECTS.md` `P22` (`P22-TS01`..`P22-TS05`, `P22-T01`..`P22-T04`). Layered `[clean] policy` (`confirm-each`, `confirm-batch`, `auto-low-risk`, `auto`, `direct`), project-layer loosening guard (`BROT203`), risk classification (`low`/`soft-risk`/`hard-stop`) in clean plans (`DEP-15`), `brot config` policy visibility, and enforcement in `brot object clean`.

### Step 6 — `L6 P23`: Selectable Soft-Delete Modes (`C-4`/`D-4`/`SK-21`/`SK-22`/`DEP-16`) (`smorinlabs/bitrot-sanitation`)
- **Target Branch / Worktree:** `feat/p23-soft-delete-modes` (`/Users/stevemorin/c/bitrot-sanitation-p23`)
- **Target Rex Tab:** `l6-brot-p23`
- **Scope:** See `PROJECTS.md` `P23` (`P23-TS01`..`P23-TS05`, `P23-T01`..`P23-T04`). Add selectable soft-delete modes beyond local files: worktree `archive` (diff patch + untracked files bundle under quarantine/archive + backup ref), local-branch `backup-ref`, PR `close` keeping branch, and `brot object restore` support for archived/backed-up objects.

### Step 7 — `L7 P24`: Pre-Tool Raw-Delete Guard (`FR-HOOK-16`/`Q-GUARD`/`DEP-10`/`OOS-3`, `v0.9.0`) (`smorinlabs/bitrot-sanitation`)
- **Target Branch / Worktree:** `feat/p24-pre-tool-guard` (`/Users/stevemorin/c/bitrot-sanitation-p24`)
- **Target Rex Tab:** `l7-brot-p24`
- **Scope:** See `PROJECTS.md` `P24` (`P24-TS01`..`P24-TS05`, `P24-T01`..`P24-T04`). Implement configurable pre-tool raw-delete guard (`[guard] mode = "off" | "warn" | "block"`, default `"off"`, project-layer tampering guard `BROT203`) inside already-declared `brot hook <h> pre-tool` within the 100 ms p95 budget (zero Codex/Muse re-approval!), plus Antigravity `PreToolUse` JSON decision envelope support. Bump to `v0.9.0`, merge via `pr-merge-flow`, tag `v0.9.0`, reinstall `~/.cargo/bin/brot`, and spawn Link 8 (`S02`).

### Step 8 — `L8 S02`: Plugin `v0.2.0` Sync for Phase 2 Features (`smorinlabs/bitrot-sanitation-skill`, `v0.2.0`)
- **Target Branch / Worktree:** `feat/s02-v020-phase2-sync` (`/Users/stevemorin/c/bitrot-sanitation-skill-s02`)
- **Target Rex Tab:** `l8-skill-s02`
- **Scope:**
  1. Update `plugins/brot/skills/brot/SKILL.md`, `references/*.md`, `docs/skills/brot.md`, `docs/design.md`, and `docs/requirements.md` for `brot v0.9.0` capabilities (`SL-04`, `DS-03`, `SK-17`/`SK-18`, `SK-21`/`SK-22`, `FR-HOOK-16` guard).
  2. Update `plugins/brot/compat.toml` to `brot = ">=0.9.0, <0.10.0"`, bump version to `0.2.0`, update `RELEASE-NOTES.md` (flagging Antigravity `PreToolUse` if added while keeping Claude Code/Codex/Muse hooks byte-identical per `HC-06a`!).
  3. Run `just gen --check`, `BROT_FIXTURES=/Users/stevemorin/c/bitrot-sanitation/tests/fixtures/hooks just test`, `skill-quality`, `agy plugin validate ./plugins/brot`, `muse plugins validate --json`.
  4. Merge via `pr-merge-flow`, fast-forward `/Users/stevemorin/c/bitrot-sanitation-skill`, tag & push `v0.2.0`, open final ledger backfill PR in `bitrot-sanitation` marking all 8 links `done`, merge via `pr-merge-flow`, reinstall/refresh local plugins, and report chain completion.
