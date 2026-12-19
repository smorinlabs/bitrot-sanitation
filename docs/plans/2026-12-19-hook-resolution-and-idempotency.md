# Plan: Canonical Resolution & Registration Idempotency (v2 — Post Claude + Codex Review)

**Date:** 2026-12-19
**Branch:** `feat/hook-resolution-idempotency` (from `origin/main` @ `896e089`)
**Schema:** v12 → v13 (`ROWS_FIT_FROM` stays `1`)

## Adversarial Plan Review Synthesis (Claude + Codex)

Independent read-only reviews by Claude (`plan_review_claude.md`) and Codex (`plan_review_codex.md`) converged on four critical blockers in v1 and surfaced major refinements:

| Finding | Reviewers | Resolution in v2 |
|---|---|---|
| **B1/B2 (Remote URL folding unsafe):** Folding SSH/HTTPS/case/ports across arbitrary hosts weakens `resolve_verified_remote_url` (`BROT507`) and flips `www.github.com` delete mode | Claude B2, Codex B1 | **Dropped remote URL folding.** Keep strict credential-stripped URL identity & `BROT507` verification. Share canonical key builders (`local_branch_locator_key`, `remote_branch_locator_key`, `pr_locator_key`) and harden `parse_remote_repo_url` (ports + IPv6). |
| **B2/B3 (Skipping `updated_at` breaks reconcile CAS guard):** `reconcile.rs:1150,1201,1295,1548` checks `updated_at` to abort stale `Gone` writes | Claude B3, Codex B2 | Add monotonic `objects.revision INTEGER NOT NULL DEFAULT 0` bumped on every object mutation and every coalesced hook registration. Check `revision` in all 4 `reconcile` CAS guards while keeping `created_at`, `updated_at`, and `status_checked_at` untouched on pure hook repeats. |
| **B1/B3 (Lazy `doctor --fix` rekeying creates duplicates):** Exact lookups miss legacy mixed-case PR rows in v12 DBs and legacy `db import` files | Claude B1, Codex B3 | Run one pure `rekey_v13_tables` both inside migration v13 (`M::up_with_hook`, after automatic backup) and inside `db import` before `import_tables`. Unambiguous PRs rewrite in place (+ `pr-merged-or-closed` blockers); safe PR collisions merge into lowest ID (preserving `action_log` & D-21 scope); claimed collisions stay untouched and are reported by permanent `doctor` check. |
| **B4/M1/M2 (Coalescing scope, lifetime boundaries, `FR-OBJ-10`):** Coalescing CLI repeats breaks `FR-OBJ-5b` validation logging, duplicates notes/blockers, and crosses resource lifetimes | Claude B4/M1/M2, Codex B4/M3/M4/M6 | Explicitly amend `FR-OBJ-10` for narrow **hook-only** coalescing (`actor.source == Source::Hook`, live `Active|Ready|Blocked|Keep`, `live_quarantine_item == None`, unchanged `needs_validation`, no note/blocker/commands, local registration via shared `local_registration_ids` helper, within current resource lifetime after latest terminal/quarantine action, monotonic `last_seen_at = max(last_seen_at, now)`). |
| **Exact-once hook delivery dedup:** All 7 harnesses send a tool call ID (`tool_use_id`, `toolCall.id`, `id`, `toolCallId`) | Claude Missed #1, Codex M1 | Add `HookEvent::call_id` across all 7 adapters and nullable `hook_events.delivery_key` with partial unique index (`WHERE delivery_key IS NOT NULL`). Duplicate `PostToolUse` deliveries record `HookOutcome::Ignored` (`IgnoreReason::DuplicateDelivery`) with `delivery_key = NULL` and perform zero side effects. |
| **M5/M7 (`~` expansion & `cloud` lowercasing):** `write_path` already joined `~`, tools like `apply_patch` create literal `./~/foo`, and `cloud` lowercasing breaks `cloud-gone` blockers | Claude M5/M7, Codex M7/M9 | **Dropped both.** |
| **M2/M3 (In-event dedup key drift):** Deduping by `(type, key)` dropped distinct rule origins | Claude M3, Codex M2/O3 | Two-stage dedup preserving `(type_key, key, origin)`: drop exact raw duplicates pre-filter, then canonical `(type_key, locator.key, origin)` post-filter. |
| **M5 (Cleaned PR replay return value & multi-session):** No-op had no `RegistrationId` and dropped new-session scope | Claude Minor, Codex M5 | Never revive `Cleaned`/`Gone` `pr` on `Source::Hook`; coalesce matching local hook registration if present, else record new-session/new-origin provenance with `revive = false` while preserving `status` and `close` metadata. |
| **M8 (`FileWrite` missing-on-disk error handling):** `lstat` in `filter.rs` would intercept `BROT101`/`BROT201` before `type_checked` | Codex M8 | Drop `Ok(OnDisk::Missing)` for hook `file` candidates (`Rule::FileWrite` and custom `file`) inside `type_checked`, preserving `BROT201` contradiction count and `BROT101` event failure. |
| **API URL parsing & `-R` fallback:** Widening `canonical_pr_url` for API URLs affects stdout scraping; dynamic `-R $VAR` fell back to `origin` | Claude Minor, Codex M10 | Keep `canonical_pr_url` for web URLs only; add separate `canonical_pr_url_or_api` for `gh api` JSON `url` fallback. Reject unresolvable explicit `-R` in `delete.rs` instead of falling back to `origin`; accept URL form of `-R` in `parse_repo_flag`. |

---

## Execution Plan (Wave 1)

### Task 1: Canonical PR Resolution & Shared Key Builders
- **`crates/core/src/types/pr.rs`**:
  - Update `canonical_pr_url`: lowercase `host`, strip default `:443`/`:80`, map `www.github.com` → `github.com`, lowercase `owner` and `repo`, strip `?query`, `#fragment`, trailing path segments, and leading zeros on `<n>`.
  - Add `canonical_pr_url_or_api(input)` supporting `api.github.com/repos/<o>/<r>/pulls/<n>` and `<host>/api/v3/repos/<o>/<r>/pulls/<n>` for explicit API JSON fallback.
  - Export `pr_locator_key(canonical_url: &str) -> String`.
- **`crates/core/src/types/git.rs`**:
  - Export `local_branch_locator_key(common_dir: &str, full_ref: &str) -> String` and `remote_branch_locator_key(common_dir: &str, full_ref: &str, remote: &str, raw_url: &str) -> String`.
  - Reuse in `BranchType::canonicalize` and `BranchType::discover`.
- **Callers (`recognize/mod.rs`, `recognize/delete.rs`, `hook/codex.rs`, `service/guard.rs`, `service/close.rs`)**:
  - Route every PR URL creation and lookup through `canonical_pr_url` (and `extract_gh_api_pr_url` falls back to JSON `url` via `canonical_pr_url_or_api`).
  - Route every branch/PR key construction in `guard.rs` and `close.rs` through the shared key builders.
  - In `recognize/delete.rs`: track when `-R`/`--repo` was explicitly given with an unresolvable value and skip emitting `DeleteTarget::Pr` instead of falling back to `origin`.
  - In `service/guard.rs`: accept URL form in `parse_repo_flag`; preserve non-default ports & IPv6 brackets in `parse_remote_repo_url`; fix stale doc comment at `:109`.
- **Tests**: Unit & proptest coverage in `types/tests.rs` (equivalence, separation, idempotency) + key-agreement tests across `register`, `guard`, and `close`.

### Task 2: Schema v13, Store Primitives, and Rekey Migration
- **`src/migrations/013_registration_idempotency.sql`**:
  - `objects.revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0)`
  - `registrations.seen_count INTEGER NOT NULL DEFAULT 1 CHECK (seen_count >= 1)`
  - `registrations.last_seen_at TEXT`
  - `hook_events.delivery_key TEXT` + `CREATE UNIQUE INDEX hook_events_delivery_key ON hook_events(delivery_key) WHERE delivery_key IS NOT NULL`
- **`crates/core/src/dbio.rs` (`rekey_v13_tables`)**:
  - Pure frozen-v13 PR rekey & safe collision merge operating on `Tables` (used by `db import` before `import_tables`) + matching SQLite migration hook in `src/sqlite.rs` (`M::up_with_hook` with `.foreign_key_check()`).
  - Non-colliding PRs rewrite `locator_key` + `locator_json` + `blockers.reference` (`pr-merged-or-closed`).
  - Colliding PRs without `clean_claims`, live `quarantine_items`, or `backup_refs` merge into lowest `id` (earliest `created_at`, protective status, `needs_validation` preserved, all child rows + `action_log.object_id` + `object-cleaned` refs repointed, `object_links` deduped/self-links dropped, `id_floor.objects` raised, summary stored in `meta['rekey.v13']`).
  - Claimed collisions stay intact and are flagged by `brot doctor`.
- **Model & Store (`model.rs`, `store/mod.rs`, `store/memory.rs`, `store/memory/dump.rs`, `src/sqlite.rs`)**:
  - Add `revision: i64` on `ObjectRow`; `seen_count: i64` and `last_seen_at: Option<String>` on `RegistrationRow` & `RegistrationView`; `delivery_key: Option<String>` on `HookEventRow`; `deduplicated: bool` on `Registered`.
  - Add `StoreRead::has_delivery_key(&self, key: &str) -> StoreResult<bool>` and `StoreTx::bump_registration(&mut self, object: ObjectId, id: RegistrationId, now: &str) -> StoreResult<()>` (atomically increments `registrations.seen_count`, updates `last_seen_at = max(last_seen_at, now)`, and increments `objects.revision`).
  - Increment `objects.revision` on every object mutation (`set_status`, `set_commands`, `set_orphaned`, `set_close_metadata`).
  - Update `tests/integration/migrations.rs`, `tests/integration/db_sqlite.rs`, and schema snapshot.

### Task 3: Hook Coalescing, Delivery Dedup, Reconcile CAS Guard, and `FileWrite` Existence
- **`crates/core/src/hook/` (`event.rs` + all 7 adapters + `dispatch.rs`)**:
  - Parse optional bounded `call_id` on `PostToolUse`-class events in all 7 adapters.
  - Add `IgnoreReason::DuplicateDelivery`.
  - In `dispatch::handle`: for `EventKind::ToolUsed` with `Some(call_id)`, construct `delivery_key = "{harness}:{session}:{event}:{call_id}"`. Pre-check `has_delivery_key` before `gather` (skipping redundant FS/git work) and re-check atomically inside the write transaction; on duplicate, record `HookOutcome::Ignored` (`delivery_key = None`) and return cleanly. On `HookOutcome::Ok`, persist `delivery_key = Some(...)`.
- **`crates/core/src/service/cloud.rs` & `crates/core/src/service.rs`**:
  - Extract `local_registration_ids` helper in `service/cloud.rs`.
  - Implement lifetime-aware hook coalescing and no-revive cleaned/gone PR protection in `Services::record_registration`.
- **`crates/core/src/service/hook.rs`**:
  - Two-stage in-event candidate dedup by `(type_key, raw, origin)` pre-filter and `(type_key, locator.key, origin)` post-filter.
  - Drop `Ok(OnDisk::Missing)` for hook `file` candidates in `type_checked`.
- **`crates/core/src/service/reconcile.rs`**:
  - Include `revision` in all 4 CAS guards (`:1148`, `:1199`, `:1293`, `:1547`).
- **`crates/core/src/service/doctor.rs` & `crates/cli/src/render.rs`**:
  - Report any non-canonical stored `pr` locator keys in `doctor`.
  - Render `(×N, last seen <ts>)` in `object view` when `seen_count > 1` (omitting default `seen_count == 1` and `last_seen_at == None` in JSON for snapshot compatibility).

### Task 4: Docs, Contract Tests, Regression Suite, and Full Gate
- Update `docs/requirements.md` (`FR-OBJ-10` narrow amendment), `docs/design.md` (schema v13, `objects.revision`, `registrations.seen_count`/`last_seen_at`, `hook_events.delivery_key`, hook coalescing), and `docs/hook-contract.md`.
- Add full contract & regression tests covering every case in both reviews (concurrent SQLite hooks, transaction rollback, resource lifetimes, reconcile CAS vs coalesced repeat, quarantine pre/post-hold, import+local identical tuples, legacy migration + import rekey + collision merge, delivery dedup across all 7 harnesses, key-agreement tests, `FileWrite` missing/contradiction/unreadable).
- Run `just all` and `just check-no-sqlite` until completely green.
