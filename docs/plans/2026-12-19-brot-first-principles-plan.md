# Phase 1 Implementation Plan & `session-chain` Blueprint — `brot` First-Principles Redesign

- **Date:** 2026-12-19
- **Governing ADR:** `docs/adr/0001-three-plane-state-and-libbrot-boundary.md` (Phase 0 Revision 14)
- **Target Repositories:**
  1. Primary: `smorinlabs/bitrot-sanitation` (canonical `/Users/smorin/c/bitrot-sanitation`, untouched; `origin/main` @ `6d09ecd`, schema `v15`)
  2. Companion: `smorinlabs/bitrot-sanitation-skill` (canonical `/Users/smorin/c/bitrot-sanitation-skill`, untouched; `origin/main` @ `38a0655`, `v0.4.0`)
- **Locked Owner Decisions:** `Q1.A`, `Q2.A` (`11B`), `Q3.B`, `Q4.A` (`10A`), `Q5.A` (`2A`), `Q6.B` (`7A`), `Q7.A`
- **Reviewer Policy:** Read-only **Codex (`codex exec --sandbox read-only`) + Claude Code (`claude --permission-mode plan --tools Read,Glob,Grep`, `ANTHROPIC_API_KEY` scrubbed)** ONLY. **Muse is retired and never invoked.**
- **Execution Mode:** Multi-link serial `session-chain` in Rex with opt-in `--yolo` (subject to explicit owner CLI confirmation at launch), guarded by `Owner Pre-Approvals`, `Threat Model`, bounded review caps (`4` implement / `3` audit), and strict per-link binary/DB/HOME/XDG isolation.

---

## 1. Per-Link Isolation Contract (Mandatory for `--yolo` Safety)

Every chain worker executes inside its own fresh git worktree branched from `origin/main` (`--no-track`) and MUST obey these isolation guards:

1. **Zero mutation of canonical checkouts:** Never run `git pull`, edit files, or run `cargo` inside `/Users/smorin/c/bitrot-sanitation` or `/Users/smorin/c/bitrot-sanitation-skill`.
2. **Zero access to live user registry (`~/.local/share/brot/brot.db`):** Every manual smoke run or `brot` invocation inside a link MUST set isolated per-attempt paths:
   ```sh
   export BROT_TEST_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/brot-chain-${LINK_ID}-XXXXXX")"
   export BROT_DB="${BROT_TEST_ROOT}/brot.db"
   export BROT_CONFIG="${BROT_TEST_ROOT}/brot_config.toml"
   export XDG_DATA_HOME="${BROT_TEST_ROOT}/xdg-data"
   export XDG_CONFIG_HOME="${BROT_TEST_ROOT}/xdg-config"
   export XDG_STATE_HOME="${BROT_TEST_ROOT}/xdg-state"
   export XDG_CACHE_HOME="${BROT_TEST_ROOT}/xdg-cache"
   ```
3. **Local worktree binary only:** Invoke `./target/debug/brot` built inside the link's own worktree — never global `~/.cargo/bin/brot`.
4. **Standard verification ladder per link (registered via `chain-ctl check`):**
   - `make check`
   - `just all` (`fmt-check`, `clippy --all-targets -- -D warnings`, `typecheck`, `nextest`, doctests, `cargo deny`, `no-tokio`)
   - `just check-no-sqlite`
   - `just msrv` (Rust 1.96)
   - Targeted `just test-slow` (migration/concurrency/clean/hook-bench suites for links touching those areas; full `just test-slow` on `R1-ADVERSARIAL`).

---

## 2. Primary Chain (`bitrot-sanitation` — `brot-first-principles`, 10 Links)

Each implementation link is scoped to <= 3 subsystems and well under 3,000 estimated LOC, with mechanical `out_of_scope` fences enforced in `brief.md` and the `chain-ctl review` Contract Envelope.

| Order | Link ID | Kind | Branch | Depends On | Core Deliverables (Proposals Covered) | Hard `out_of_scope` Fences |
|---:|---|---|---|---|---|---|
| 1 | `L1A-SCHEMA` | `implement` | `feat/fp-01a-migration16-three-plane` | — | **Single schema window (`Migration 16`):** commit ADR-0001 + Phase 2 gated `[?]` stub in `PROJECTS.md`; rebuild `objects` (drop table-wide `UNIQUE`, add 7 plane columns incl. `ledger_state = 'abandoned'` + M6 `IS NOT NULL` CHECK + partial unique `objects_live_locator` + `objects_locator_history` + `objects_unverified_absent` + `objects_live_status`), add `backup_refs.restore_started_at`, rebuild `sessions` (`harness TEXT` + nullable `instance_id TEXT` + `sessions_instance_cwd` index for `#8`/`#9`); add `"backup_refs"` to `dbio::ID_TABLES` (`id_floor.backup_refs`) in both stores; `HarnessSlug` across all stored rows & aggregate readers (`HookEventStats`, `RegistrationStats`); 3-plane `derive_status` (incl. `status_reason`, retiring stored `Ready` conservatively); live-first `object_by_locator` + `objects_by_locator_all`; move PR alias resolution into engine (`service/pr_alias.rs` + all callers); version-aware `db import`/`export` (`ROWS_FIT_FROM = 1`, exact import order: `<14` rekey -> `<16` backfill incl. Step 3a registration classification/repointing + Step 3b held-backup detachment clearing `quarantine_item_id` -> P36 imported pass -> rebuild `meta['rekey.v14']`, `InMemoryStore` live-uniqueness parity, real v1–v15 + v16 multi-lifetime fixtures); `clean_tx` delete-before-derive & invariant update; `lifetime` SQL guarding `ledger_state != 'restoring'`; remove `clean::not_built` (`#12`). | `crates/core/src/skill/`, `crates/cli/src/skill.rs`, `src/skill_install.rs`, `crates/core/src/clean/policy.rs`, `src/refresh.rs`, `crates/cli/src/commands.rs` (new subcommands) |
| 2 | `L1B-LIFECYCLE` | `implement` | `feat/fp-01b-unverified-close-and-restore` | `L1A-SCHEMA` | **3-plane runtime consumers (`#1` + `#11B`/`Q2.A`):** `#1` unverified hook closes write `absent(unverified)` (`is_pending_unverified_close()` + shared `needs_close_verification()` + `confirm_pending_close` across `close.rs`, `scope.rs`, `evaluate.rs` returning `Tri::FalseBecause` to reopen blockers, `reconcile.rs` Pass 1/2, `doctor.rs`, `clean_fresh.rs`, `status_sweep.rs`, `service.rs`), preserving `needs_validation`/`validation_reason`/`intent`, keeping `preserve_unverified` for unverifiable `cloud`/`custom`, handling `keep`+absent in Pass 2, excluding active claims & `restoring` from hook closes; downgrade OpenCode `clearedFrom` to `link_source = "inferred"` + `SCOPE_CTE` provenance distinction; `#11B` atomic 3-phase `restoring` reservation + `recover::Facts` `restoring` dispatch + per-variant crash recovery + guarded `transition_to_live_checked` (`--assume-lost` detaching held backup refs + logging `backup_ref_detached`, revival resets `intent='ephemeral'` & 3-state `OnDisk`, newest-row revival rule with two-part pre-v8 fallback guard, `object_owners` & `inferred_only` registration-ID filter), `contained.rs` / `guard.rs` / `status_sweep.rs` worktree-map live-locator vs. held-`quarantine_path` separation, `purged_tx` non-reactivation + 4-part `backup_refs` purge ownership/ABA/restore guard under `LockName::Object` + `db prune` pre-v8 backup protection, `doctor --discover` recreated-candidate tests, full `quarantine -> recreate -> clean -> restore` + inbound-blocker purge + detach/prune ABA E2E tests. | `src/migrations/`, `crates/core/src/skill/`, `crates/core/src/clean/policy.rs`, `src/refresh.rs` |
| 3 | `L2-CLEAN-PLAN` | `implement` | `feat/fp-02-expect-plan-and-policy` | `L1B-LIFECYCLE` | **Approval-bound plans & `Q3.B` policy (`#3` + `#10`/`Q3.B`/`Q4.A`):** Shared canonical fingerprint serializer + `DigestPort` + `FsAtPort::file_digest` (`sha2` in facade, core stays `sha2`-free) + `verify_expected_plan` + `Q3.B` confirmation policy engine across BOTH `brot object clean` and `brot sweep` (`--expect-plan <fp>`, deferring newly unblocked Pass 3 sweep branches for fresh approval under non-TTY `Q3.B`, demote `--on-behalf-of user` to audit hint, refuse bare `--yes` with `BROT205`, refuse drift with `BROT509`, log `plan_fingerprint` in `action_log.detail`, keep all 5 `[clean] policy` levels `Q4.A`, freeze `UC`/`UX`/`UG` grammar); seal `ApprovedPlan` constructor/fields private to pipeline (compile-fail test); unified single/multi-target `object clean --dry-run` surfacing all pre-gate refusals + structured `B1` `.env`/ignored-loss JSON; dedicated `already-gone` convergence path covering Stage 1 verified `Gone` (excl. `abandoned`) and Stage 2 vanished (`BROT502` -> `already-gone`) with lock/recheck/CAS/preview/audit. | `src/migrations/`, `crates/core/src/skill/install.rs`, `crates/core/src/skill/json_hooks.rs`, `src/refresh.rs`, `crates/core/src/hook/` |
| 4 | `L3-HOOK-PERF-MAINT` | `implement` | `feat/fp-03-hook-bounds-and-maintain` | `L2-CLEAN-PLAN` | **Hook bounds, read purity, `notify` default, `brot maintain` & `brot db init` (`#2`/`Q5.A` + `#5`):** Move fallback `worktree_absent_in_git` out of SQLite write tx in `close.rs`; replace full-table `objects(None)` scans in `guard.rs` and `close.rs` with filtered indexed queries (`objects_live_status`/`objects_live_locator`); namespace refresh locks (`src/refresh.rs`, `src/hook.rs`) by canonical DB path/identity hash; route ALL read commands (incl. report-only `doctor`, amending `FR-STAT-9` per `M9`) through `open_read_only` with zero writes, zero background workers, and empty+exit 0 on missing DB; set `[delete] auto-purge` and `[reconcile] mode` default to `notify` (`Q5.A`, `background` alias for `on-write`) + `maintenance_due: true` JSON hints + explicit `brot maintain`; add explicit idempotent `brot db init` (`#5`). | `src/migrations/`, `crates/core/src/skill/install.rs`, `crates/core/src/skill/json_hooks.rs`, `crates/core/src/hook/` |
| 5 | `L4-INTROSPECT-STATIC` | `implement` | `feat/fp-04-session-introspect-and-json-v` | `L3-HOOK-PERF-MAINT` | **Agent introspection, attribution guard, static `skill view`, JSON `"v"` pinning (`#4`):** Unify read-only hook/config detection into one lazy `IntegrationReport` shared across `doctor`, `skill status`, and `session current`; add fast zero-probe `brot session current -o json` (`whoami`); add single-call read-only `brot session report -o json` built on PR #86's `brot status` core (replacing 6-cmd `end_report.md`); fix missing-attribution global widening in `service.rs` (`object list`, `blocker list`, `doctor` -> explicit `unresolved-attribution`); make `brot skill view` 100% static (line 1 points to `session current` & `status`) and update embedded skill topics; pin all agent-facing `-o json` outputs (`status`, `sweep`, `check`, `session current|report`, `object clean --dry-run`) with `"v": 1` + `insta` snapshot contracts. | `src/migrations/`, `crates/core/src/skill/install.rs`, `crates/core/src/skill/json_hooks.rs`, `crates/core/src/clean/policy.rs` |
| 6 | `L5-SETUP-LIBBROT` | `implement` | `feat/fp-05-setup-crate-and-receipts` | `L4-INTROSPECT-STATIC` | **`crates/setup` extraction, `HarnessSpec`, receipts + `sha2` (`#7`/`Q6.B` + `#8` + `#12`):** Consolidate compiled `HarnessSpec` metadata table (`#8`); extract `crates/setup` (`bitrot-sanitation-setup`: `install.rs`, `json_hooks.rs`, `SkillInstallPort`, `FakeSkillInstallPort`, `brot skill install --print`); delete growing SHA-256 history lists and 130-line hand-rolled SHA-256, replacing with per-entry `$XDG_STATE_HOME/brot/` receipts using `sha2` + frozen one-time `legacy_migrate.rs` (preserving edited/plugin files); decouple `config.rs:17,901,1150`, `ports.rs` (`HarnessConfigPort`), `fakes.rs` (`FakeHarnessConfig`), `store/contract.rs` hook/doctor suites, `context.rs` (`HarnessSlug`), and `service/doctor.rs:16,26` (`doctor_core` vs `doctor_hooks`); update `workspace_edges.rs` (dynamic `workspace_names()` 4-crate DAG + complete engine->integration import guard exempting `service.rs` composition root), `deny.toml` (`sha2` restricted to `["bitrot-sanitation-setup", "bitrot-sanitation"]`), `justfile`, and CI shards. | `src/migrations/`, `crates/core/src/clean/`, `crates/core/src/service/clean/` |
| 7 | `L6-HOOK-V2-GEN` | `implement` | `feat/fp-06-hook-v2-and-asset-gen` | `L5-SETUP-LIBBROT` | **Structured hook `"v": 2` envelope + single-source asset generator + capability negotiation (`#6` + `#9` Rust side):** Add `"v": 2` structured stdin JSON envelope (`v`, `session`, `instance_id`, `call_id`, `cwd`, `pid`, `event`, `evidence`, `harness_fields`; `v1` fallback + deterministic `v2` `delivery_key` fingerprint); wire SQLite-backed multi-instance / `clearedFrom` lineage tracking using `sessions.instance_id` added in `L1A-SCHEMA` Migration 16; implement single-source one-way asset generator emitting canonical `SKILL.md` stub, hook JSON/TOML, adapter templates, and deterministic capability negotiation (`guide-v1`, `hook-v1`, removing `<0.12.0` cap model). | `src/migrations/`, `crates/core/src/clean/`, `crates/setup/` |
| 8 | `R1-ADVERSARIAL` | `adversarial-review` | `chore/fp-r1-adversarial-review` | `L6-HOOK-V2-GEN` | Full cross-link read-only Codex + Claude Code audit over `L1A-SCHEMA`..`L6-HOOK-V2-GEN` + complete verification (`make check`, `just all`, `just check-no-sqlite`, `just msrv`, full `just test-slow` incl. `hook_bench` p95 < 100 ms). Path A if clean; surgical Path B if findings arise. | `src/migrations/` (no new migrations) |
| 9 | `CI-AUDIT` | `ci-audit` | `chore/fp-ci-audit` | `R1-ADVERSARIAL` | Measure CI workflow durations, verify macOS + Linux + MSRV shards with `crates/setup`, check flakiness/hook coverage. Path A if clean; surgical Path B under 1,500 lines if defects found. | Production domain refactors (`crates/core/src/clean/`, `crates/core/src/service/`) |
| 10 | `CLOSEOUT` | `closeout` | — | `CI-AUDIT` | Verify all check & review SHA-256 digests, verify zero open carry-forward items, prune verified link worktrees, report ready state to launch Companion Chain (`bitrot-sanitation-skill`). | — |

*(Note: 10 links total in Primary Chain — 7 bounded `implement` links + 1 `adversarial-review` + 1 `ci-audit` + 1 `closeout`.)*

---

## 3. Companion Chain (`bitrot-sanitation-skill` — `brot-skill-thin-shim`, 4 Links)

Launched **immediately after `L6-HOOK-V2-GEN` merges** into `bitrot-sanitation` `origin/main` (because `chain-ctl` binds one git repository per chain). All worktrees branch cleanly from `bitrot-sanitation-skill` `origin/main` (`38a0655` or newer); canonical checkout stays untouched.

| Order | Link ID | Kind | Branch | Depends On | Deliverables (Proposals Covered) |
|---:|---|---|---|---|---|
| 1 | `S1-GEN-CAP` | `implement` | `feat/fp-s1-generated-assets-and-caps` | — | Wire `bitrot-sanitation` one-way asset generator (`#6`), add CI `git diff --exit-code` drift check, delete the 702-line custom YAML/TOML/diff parsers in `tests/parity.py` (retaining behavioral guide-routing & real-`brot` replay tests), replace `compat.toml`'s `<0.12.0` cap + LLM semver check in `SKILL.md` with deterministic capability negotiation (`guide-v1`, `hook-v1`). |
| 2 | `S2-THIN-OPENCODE` | `implement` | `feat/fp-s2-thin-opencode-shim` | `S1-GEN-CAP` | Migrate `plugins/brot/opencode/brot.js` (518 LOC) to `"v": 2` structured envelope (`#9`), move `clearedFrom` / multi-instance dedup / ownership state to `brot`/SQLite, retain only host-forced callbacks, verify with `opencode.test.mjs` + real-`brot` replay. |
| 3 | `S3-THIN-PI-DSH` | `implement` | `feat/fp-s3-thin-pi-and-dsh-shims` | `S2-THIN-OPENCODE` | Incrementally thin `plugins/brot/pi/brot.ts` (444 LOC) and `plugins/brot/deepseek-harness/brot.mjs` (501 LOC) to `"v": 2` structured envelope (`#9`) one shim at a time, verified with `pi.test.mjs`, `deepseek-harness.test.mjs`, and real-`brot` replay. |
| 4 | `S4-CLOSEOUT` | `closeout` | — | `S3-THIN-PI-DSH` | Verify all check & review digests, prune worktrees, and summarize release readiness for both repos. |

---

## 4. `session-chain` Policy Summary (For Owner Sign-Off Before `chain-ctl init`)

- **Worker agent:** configurable at launch (`--agy`, `--claude`, or `--codex`; `--agy` makes BOTH `codex` and `claude` independent reviewers!).
- **Reviewers:** `[{"cli": "claude", "scrub_env": ["ANTHROPIC_API_KEY"], "timeout_sec": 1800}, {"cli": "codex", "sandbox": "read-only", "timeout_sec": 1800}]` (**Codex + Claude Code ONLY — NO Muse**).
- **Trust & Permissions:** `--trust` enabled (default for `session-chain`); `--yolo` passed explicitly on CLI **only after explicit owner CLI confirmation**, guarded by `Owner Pre-Approvals`, `Threat Model`, and Section 1's per-link DB/HOME/XDG isolation.
- **Review budgets:** `max_review_rounds_implement: 4`, `max_review_rounds_audit: 3`, `max_transient_review_retries: 2`, `single_flight: "chain"`, `versioning: "none"` (assign minor release version cleanly after closeout), `auto_close_prev: false`, `watchdog: false`.
- **Preflight & Gate Status (Verified 2026-12-19):**
  1. `chain-ctl preflight --agent agy --reviewer codex --reviewer claude --probe-auth` passed (`"ok": true, "warnings": []`).
  2. Both chain specs passed `chain-ctl init --dry-run` (`"ok": true`).
  3. Phase 0 ADR-0001 passed dual review (`Claude Code VERDICT: PASS` on Rev 12; `Codex VERDICT: PASS` on Rev 14).
  4. **Pending:** Final owner sign-off on ADR-0001 (incl. `FR-STAT-9` amendment making report-only `brot doctor` strictly read-only), this Phase 1 plan, worker agent selection, and explicit `--yolo` launch approval.
