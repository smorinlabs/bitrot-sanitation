# ADR-0001: Three-Plane Object State Model, Internal `libbrot` Boundary, and Phase 2 Gating

- **Status:** Ready for Owner Sign-Off (Phase 0 Revision 14 — Claude Code `VERDICT: PASS` on Rev 12 + Codex `VERDICT: PASS` on Rev 14; Rev 13–14 added only Codex's additive `backup_refs` purge/ID-floor and `db prune` pre-v8 guards plus Claude's two non-blocking wording notes)
- **Date:** 2026-12-19
- **Baseline:** Worktree `feat/brot-first-principles` @ `ac4a039` (`v0.11.0`, SQLite schema `v15`; `origin/main` advanced to `6d09ecd` via PR #88/#89 with zero schema changes — still schema `v15`); `bitrot-sanitation-skill` `origin/main` @ `38a0655` (`v0.4.0`)
- **Owner Decisions Locked (2026-12-19):** `Q1.A`, `Q2.A` (`11B`), `Q3.B`, `Q4.A` (`10A`), `Q5.A` (`2A`), `Q6.B` (`7A`), `Q7.A`

---

## 1. Context and Problem Statement

`bitrot-sanitation` (`brot`) has a sound, crash-safe cleanup core (`plan_clean` -> `effects` -> `execute`, advisory locks, reversible quarantine/archive/backup-ref undo, absolute deny list, fail-open hooks, and PR #86's `brot status`/`brot sweep`/`brot check` safety checks). Four structural defects accumulated around that core across schemas `v1`–`v15`:

1. **Conflated 8-value `objects.status` column (`001_init.sql`):** A single column mixes user intent (`keep`), observed reality (`gone`, `cleaned`), blocker state (`blocked`), stale check output (`ready`), and active execution/recovery (`cleaning`, `quarantined`). Consequently:
   - Unverified hook closes (`gh pr close` in `crates/core/src/service/close.rs:995-1012`) write `status = 'cleaned'` with `close_verified = 'unverified'` and clear `needs_validation`, causing `scope::cleanup_state` (`crates/core/src/service/scope.rs:110-120`) to report `Clean` while `evaluate::object_cleaned` (`crates/core/src/service/evaluate.rs:48-55`) returns `Unknown` and `reconcile` (`crates/core/src/service/reconcile.rs:574,784,822`) special-cases `Status::Cleaned && Unverified`.
   - `Status::Ready` persists as a stale stored status even though live readiness is computed dynamically by `brot status` and `brot sweep`.
   - `UNIQUE(type, locator_key)` spans all rows regardless of lifecycle, so recreating a file at a quarantined path silently attaches new ownership and provenance to the old quarantined `ObjectId` (`crates/core/src/service.rs:1100-1250`), and `quarantine purge` can later reactivate that row after deleting its payload (`crates/core/src/service/quarantine.rs:1895-1957`).
2. **Closed SQLite harness enum (`sessions.harness`) and closed Rust deserialization:** Four of 15 migrations (`006`, `011`, `012`, `013`) were 37-line table rebuilds solely to add one harness name string, blocking hooks on existing harnesses until `doctor --fix` runs, and Rust readers still deserialize stored harness columns through a closed enum.
3. **Blurred core vs. setup/integration perimeter:** `crates/core` (`bitrot-sanitation-core`) currently houses 4,899 lines of interactive harness file-installation and JSON hook-patching code (`crates/core/src/skill/install.rs` + `json_hooks.rs`), including hardcoded commit SHA-256 history arrays and a 130-line hand-rolled SHA-256 implementation, alongside domain cleanup logic.
4. **Two-repo drift & hard version ceiling:** `bitrot-sanitation-skill` duplicates integration templates, maintains 702 lines of custom YAML/TOML parsers (`tests/parity.py`), caps `compat.toml` at `brot = ">=0.11.0, <0.12.0"`, and hosts ~500-LOC stateful JS/TS shims (`opencode/brot.js`, `pi/brot.ts`, `deepseek-harness/brot.mjs`).

This ADR defines the Phase 0 target architecture so Phase 1 executes all approved redesign work (`#1`–`#12`) against one unified schema migration (`Migration 16`) and one enforceable internal crate boundary.

---

## 2. Decision Part A: Three Orthogonal State Planes and Pure Derived `status`

### 2.1 The Three Planes

Every tracked object's state is separated into three orthogonal planes:

1. **Plane 1 — Intent (`objects.intent`):** What the owner wants `brot` to do with this object.
   - `ephemeral` — eligible for cleanup when safety checks and policy permit.
   - `pinned` — protected from cleanup and from silent `gone` transitions (projects to legacy `keep`).

2. **Plane 2 — Observed Reality + Confidence (`objects.observed_*`):** The latest fact `brot` actually observed about the external resource, paired with how certain that observation is. Administrative disposal (`disposed`) or operator loss declaration (`abandoned` via `--assume-lost`) **never** fabricates verified absence when no observation was made.
   - `observed_state`: `exists` | `absent` | `unknown`
   - `observed_confidence`: `verified` | `unverified` (REQUIRED `NOT NULL` when `observed_state IN ('exists', 'absent')`) or `NULL` (REQUIRED when `observed_state = 'unknown'`).
   - `observed_fingerprint`: nullable `TEXT` (optional content/revision identity such as Git commit SHA, inode/mtime token, or PR state snapshot).
   - `observed_reason`: nullable `TEXT` (diagnostic explanation for why the state is `unknown` or how `absent`/`exists` was observed).
   - `observed_at`: nullable `TEXT` (RFC 3339 UTC timestamp of the observation).

3. **Plane 3 — Execution & Undo Ledger (`objects.ledger_state` + `clean_claims`, `quarantine_items`, `backup_refs`):** Active cleanup/restore locks and completed, abandoned, or reversible disposal records, decoupled from live locator ownership.
   - `ledger_state`:
     - `none` — no active claim, no in-flight restore, no held quarantine item, not disposed/abandoned.
     - `claiming` — active cleanup claim row exists in `clean_claims` (or orphaned pre-v4 `cleaning` row awaiting `doctor --fix` recovery).
     - `restoring` — transactional restore reservation in progress (`quarantine_items.restore_started_at IS NOT NULL` or `backup_refs.restore_started_at IS NOT NULL`).
     - `quarantined` — active `held` item exists in `quarantine_items` (file/directory/worktree archive moved into quarantine).
     - `disposed` — completed cleanup (`hard`, `trash`, `backup-ref`, `close`, verified local hook close, `mark-cleaned`, idempotent `already-gone` convergence, or `quarantine purge`). **Explicitly permitted alongside a `held` row in `backup_refs`** (for cleaned branches and `backup-ref` worktrees): the live locator slot is free while `backup_refs` remains restorable by `ObjectId`.
     - `abandoned` — operator-declared lost via `doctor --fix --assume-lost` when quarantine/volume evidence is unavailable (`recover/tests.rs:1078-1086`), or `--assume-lost` on a `quarantined` row whose payload is missing. Projects to `Status::Gone` while honestly preserving `observed_state = 'unknown'` and `observed_confidence = NULL`.
   - Recovery records (`quarantine_items` and `backup_refs`) remain independently addressable by `object_id` (`obj_<n>`) even after a new live object claims the original `(type, locator_key)` slot.

### 2.2 Pure Derived Compatibility Projection: `derive_status`

Existing CLI table outputs, JSON payloads, `--status` filters, and SQLite indexes continue to expose the backward-compatible `status` and `status_reason` columns (`objects.status`, `objects.status_reason`), recomputed synchronously on every write transaction **after** any `clean_claims` / `quarantine_items` / `backup_refs` mutations commit in that transaction (`status.rs:35`):

| Priority | Condition (Planes 1–3 + Open Blockers) | Derived `status` | Derived `status_reason` | Live Locator Owner? (`is_live_locator`) |
|---:|---|---|---|---|
| 1 | `ledger_state IN ('claiming', 'restoring')` | `cleaning` | Requested transition reason (or preserved current reason when unchanged) | **Yes** (holds unique live slot) |
| 2 | `ledger_state == 'quarantined'` | `quarantined` | Requested transition reason (or preserved current reason) | **No** (recovery obligation only) |
| 3 | `ledger_state == 'disposed'` | `cleaned` | Requested transition reason (or preserved current reason) | **No** (terminal; may still hold `backup_refs`) |
| 4 | `ledger_state == 'abandoned'` | `gone` | Requested `--assume-lost` reason (or preserved current reason) | **No** (operator `--assume-lost`; `observed` stays `unknown`) |
| 5 | `intent == 'pinned'` | `keep` | Requested pin reason (or preserved current reason; missing note surfaced by `doctor`/`reconcile` without flipping status) | **Yes** |
| 6 | `observed_state == 'absent' && observed_confidence == 'verified'` | `gone` | `observed_reason` / requested reason (or preserved current reason) | **No** |
| 7 | `open_blockers > 0` | `blocked` | `"{n} open blocker(s)"` (always tracks live open-blocker count) | **Yes** |
| 8 | Otherwise | `active` | `"no open blockers"` when unblocking from `blocked`, else requested reason (or preserved current reason when unchanged) | **Yes** |

**Authoritative live-locator set vs. recovery obligations:**
- `ObjectRow::is_live_locator()` is `matches!(self.status, Status::Active | Status::Blocked | Status::Keep | Status::Cleaning)` — equivalently `status NOT IN ('cleaned', 'gone', 'quarantined')`. A claimed stale worktree (`observed = absent(verified)`, `ledger = claiming`) projects `Status::Cleaning` (priority 1) and therefore **is** a live locator owner while claimed.
- `ObjectRow::is_outstanding()` remains `status NOT IN ('cleaned', 'gone')` for end-of-session reporting and `object list`.
- **Live-only path maps:** `clean/contained.rs` (`find`, `quarantined_absent`), `service/guard.rs` (`match_store`), and `service/status_sweep.rs` worktree path maps (`status_sweep.rs:1382-1406`) index and match `original_path` **ONLY for `is_live_locator()` objects**, so historical `quarantined`/`cleaned`/`gone` rows never block cleaning a recreated object or shadow a live worktree owner. Held quarantine payloads are protected separately by matching against `quarantine_items.quarantine_path WHERE state = 'held'` (in `contained.rs`, `guard.rs`, and preserving quarantine tamper detection in `service/close.rs:816-845`).

**Key state-transition invariants:**
1. **`Status::Ready` is retired as a persisted status (Proposal `#3`).** `derive_status` never emits `Status::Ready`. Readiness is evaluated live on demand by `brot status`, `brot sweep`, and `brot doctor`. Historical `ready` values remain accepted only when parsing `v1`–`v15` `db import` rows, `close_prior_status`, or `clean_claims.prior_status`, normalizing conservatively to `observed_state = 'unknown', observed_confidence = NULL, ledger_state = 'none'` (`active` or `blocked` per actual open blockers).
2. **One shared close-verification predicate & unified confirmation transition (Proposal `#1`):**
   - Define two exact predicates on `ObjectRow`:
     - `is_pending_unverified_close()`: `observed_state == Absent && observed_confidence == Some(Unverified) && ledger_state == None`.
     - `needs_close_verification()`: `is_pending_unverified_close() || (ledger_state == Disposed && close_verified == Some(Unverified))`.
   - **Hook-close exclusion (`close.rs:974-993`):** Both verified and unverified hook closes MUST skip any object that has an active `clean_claims` row OR has `ledger_state == 'restoring'` (preserving existing behavior that allows auto-closing unclaimed orphaned `cleaning` rows without claim rows).
   - When an unverified hook close (`gh pr close`, remote close, or custom `cloud`/`custom` close rule) fires on an eligible object:
     - Write `observed_state = 'absent'`, `observed_confidence = 'unverified'`, `close_verified = 'unverified'`, `close_rule = <rule>`, `close_bypass = <0|1>`.
     - Set `ledger_state = 'none'` explicitly (clearing `'claiming'` if the target was an unclaimed orphaned `cleaning` row without a claim row, so `is_pending_unverified_close()` becomes `true` and Pass 1 / `--unverified-close` see it), while leaving `intent`, `needs_validation`, and `validation_reason` **unchanged**.
     - `derive_status` projects `active`, `blocked`, or `keep` — **never** `cleaned`.
   - **Shared consumers:**
     - `scope::cleanup_state`: sees `active`/`blocked`/`keep`, so sessions never falsely report `Clean`.
     - `object list --unverified-close`, `reconcile` Pass 1 candidates, and `reconcile` due/remaining counters: ALL filter on **`needs_close_verification()`** (retaining Pass 1's existing `cloud`/`custom` skip so offline `mark-cleaned` rows on verifiable types are still verified when `brot reconcile --verify-only --all` runs later!).
     - `evaluate::object_cleaned`: returns `Tri::FalseBecause("target auto-close is unverified; run 'brot reconcile --verify-only --all' ...")` (NOT `Tri::Unknown`!) whenever `needs_close_verification()` holds. Because `next_state(&Tri::FalseBecause(_), BlockerState::Satisfied) == BlockerState::Open` (`evaluate.rs:101-105`), any previously `Satisfied` `object-cleaned` blocker is deterministically reopened to `Open`, preventing `object clean` (`clean_fresh.rs:207-220`) or `brot sweep` from proceeding past an unverified dependency! Returns `Tri::True` ONLY when `ledger_state == Disposed && close_verified != Some(Unverified)`, and `Tri::False` otherwise.
     - **One shared `confirm_unverified_close` / false-close helper (operating on `needs_close_verification()`):** Whenever `reconcile` Pass 1, `doctor --fix`, `clean` Stage 2 (`clean_fresh.rs:226`), or `brot sweep` positively verifies absence on a row satisfying `needs_close_verification()`, ALL four callers invoke one shared helper setting `observed_state = 'absent'`, `observed_confidence = 'verified'`, `close_verified = 'verified'`, and `ledger_state = 'disposed'` (keeping `disposed` if already `disposed`, projecting `Status::Cleaned` — never flipping a pending close to `Status::Gone`). On verified false close (resource still exists): if `ledger_state == None`, set `observed_state = 'exists'`, `observed_confidence = 'verified'`, and clear `close_*` metadata; if `ledger_state == Disposed` (the row already freed its live locator slot), acquire `LockName::Object(id)` before detaching (serializing with `quarantine purge`), restore `intent = 'pinned'` when `close_prior_status == Some(Status::Keep)` (`reconcile.rs:1348-1352`) BEFORE clearing `close_*` metadata, detach any `held` `backup_refs` generation(s) onto dedicated historical `disposed` `ObjectId`(s) in the same transaction (reusing the Step 3b split helper so no reopened live object retains held `backup_refs`), and reopen through `transition_to_live_checked` — and inside `reconcile` Pass 1, if another live row already occupies `(type, locator_key)` or the object lock is held elsewhere, report the collision/lock in `ReconcileReport` and **skip that row** without aborting the batch. *(Mandatory regression tests: offline `mark-cleaned` -> online `reconcile --verify-only` unblocks dependents, plus false-close `exists` reopen preserving `keep` pin, detaching held backup refs, and occupied-locator skip.)*
     - `reconcile` Pass 2 (stale-open scan): explicitly **excludes** `is_pending_unverified_close()` rows so Pass 1 and Pass 2 never conflict. For verified-absent open `pr` objects (merged or closed on remote forge, **including pinned `keep` PRs**, preserving `reconcile.rs:2182-2185`), Pass 2 sets `observed_state = 'absent', observed_confidence = 'verified', ledger_state = 'disposed'` (with `close_bypass = 1`, `close_prior_status = 'keep'` when previously pinned — Priority 3 `disposed` projects `Status::Cleaned` so `object-cleaned` dependents unblock); for verified-absent ephemeral non-PR open objects, Pass 2 sets `observed_state = 'absent', observed_confidence = 'verified', ledger_state = 'none'` (projecting `Status::Gone`).
     - `Services::refresh`: preserves `close_*` metadata on live rows while `is_pending_unverified_close()` holds (clearing `close_*` only on verified `exists`, verified disposal, or revival).
3. **Non-PR pinned (`keep`) object verified absent in `reconcile` Pass 2:**
   - Because `intent == 'pinned'` (`keep`) outranks `absent(verified)` (`gone`), `reconcile` Pass 2 MUST NOT attempt to project `Status::Gone` onto a **non-PR** pinned object (`reconcile.rs:976,1080-1084`; merged/closed pinned PRs follow item 2 above -> `disposed`/`cleaned` per `reconcile.rs:2182-2185`). For non-PR pinned objects found absent, Pass 2 records `observed_state = 'absent', observed_confidence = 'verified', observed_at = now`, keeps `intent = 'pinned'` and `ledger_state = 'none'` (`status = keep`), reports the pinned object as missing on disk (matching `doctor.rs:451-453`), and skips re-probing non-PR pinned rows already marked `observed = absent(verified)` until re-observed or unpinned.
4. **Administrative disposal (`mark-cleaned` / `custom` `MarkOnly`) vs. verified observation:**
   - `object mark-cleaned` continues refusing `Status::Keep` (`service.rs:1677-1679`); to manually dispose a pinned pending close (especially `cloud`/`custom`, which `reconcile` skips), the operator must first unpin (`brot object update <id> --status active`) and then run `brot object mark-cleaned <id>`.
   - `object mark-cleaned` on an unverifiable target (`cloud` without `--check-command`, `custom` `MarkOnly`) sets `ledger_state = 'disposed'` while preserving the honest Plane 2 observation (`unknown` or existing observation) — never fabricating `absent(verified)`.
   - On a pending unverified close (`is_pending_unverified_close()`, unpinned):
     - For unverifiable types (`cloud` without `--check-command`, `custom` `MarkOnly` in `finish_tx`), explicit `object mark-cleaned` / `MarkOnly` transitions `ledger_state = 'disposed'` while **strictly preserving `close_verified = 'unverified'`** (preventing permanent deadlock when `reconcile` skips `cloud`/`custom` at `reconcile.rs:859-862`).
     - For normally verifiable types (`pr`, `branch`, `file`, `directory`, `worktree`), `object mark-cleaned` probes existence first: `Exists` refuses `BROT503` (updating `observed = exists(verified)` and clearing `close_*` metadata); `Absent` routes through `confirm_unverified_close` (`observed = absent(verified)`, `close_verified = 'verified'`, `ledger_state = 'disposed'`); `Unknown` (inconclusive probe, e.g., offline `gh` or missing parent directory) allows explicit human/agent `mark-cleaned` to set `ledger_state = 'disposed'` while **strictly preserving `close_verified = 'unverified'` and `observed_state = 'unknown'`** (matching `service.rs:1765-1771`'s `preserve_unverified` rule; `reconcile` Pass 1 later verifies or reopens it via `needs_close_verification()`).
     - In all cases where `close_verified == Some(Unverified)` is preserved on a `disposed` row, `evaluate::object_cleaned` returns `Tri::FalseBecause`, keeping dependents safely blocked until absence is verified.
5. **Claim lifecycle, `restoring` dispatch, and `--assume-lost` safety (`clean_tx.rs`, `recover.rs`, `recovery.rs`):**
   - Taking a claim (`claim_tx`) sets `ledger_state = 'claiming'` while **preserving** `objects.observed_*` (never overwriting prior verified absence on a stale worktree with `unknown`).
   - Releasing (`release_tx`) or finishing (`finish_tx`) a claim **deletes `clean_claims` rows FIRST**, then updates `ledger_state` (`none`, `quarantined`, or `disposed`) and `observed_*` (never clearing `close_verified = 'unverified'` without verified absence), and finally computes and persists `(status, status_reason) = derive_status(...)`. Update the invariant at `service/clean_tx.rs:276-280` to distinguish `claiming` (claim row required, except legacy pre-v4 orphans) from `restoring` (no claim row; `restore_started_at IS NOT NULL` on `quarantine_items` or `backup_refs`).
   - **Carry `ledger_state` and held `backup_refs` in `recover::Facts` (`service/recover.rs:181-213`)** and dispatch `ledger_state == Restoring` **BEFORE** `Status` in `clean/recovery.rs:322-334` so `doctor --fix` never treats a `restoring` quarantine item as a `Cleaning` anomaly (`recovery.rs:341`) and never sends a `backup_refs` restore down `EndNeedsValidation` (`recovery.rs:365`).
   - **Guarded non-live -> live transitions & `--assume-lost` safety:**
     - `--assume-lost` (`service/recover.rs:1013-1041`) starting from `ledger_state == 'quarantined'` MUST **ALWAYS** end in `ledger_state = 'abandoned'` (`Status::Gone`, `observed = unknown`) **even if a recreated file exists at `original_path`** (preventing both `objects_live_locator` violations and silent adoption of an untracked recreated file!). When `--assume-lost` abandons a `quarantined` or `restoring` worktree archive whose `quarantine_items` row is marked `abandoned` (under `LockName::Object(id)`), any still-`held` `backup_refs` generation(s) on that object MUST be detached in the same transaction onto dedicated historical `disposed` `ObjectId`(s) (clearing `quarantine_item_id = NULL` and logging `backup_ref_detached`, reusing the Step 3b split helper) whether the object ends `abandoned` or (from `restoring` with present target) `active` (mandatory fixture covering both).
     - `--assume-lost` may transition `"present -> active"` ONLY for objects that ALREADY own the live locator slot (`ledger_state IN ('claiming', 'restoring')`). On a standalone `backup_refs` restore (`ledger_state == 'restoring'` with no active `quarantine_items` row), `--assume-lost` MUST, under `LockName::Object(id)` and in the same transaction, clear `restore_started_at = NULL` and detach every still-`held` generation onto its own dedicated historical `disposed` `ObjectId` (clearing `quarantine_item_id = NULL` and logging `backup_ref_detached`, reusing the Step 3b split helper), whether the original object ends `active` (present) or `abandoned` (absent). *(Mandatory regression fixture covering both present and absent outcomes and asserting `brot object restore <hist_id>` still addresses the detached backup.)*
     - Every other non-live -> live transition in the codebase (including `service.rs:1750-1753` cloud `mark-cleaned` re-activation and `service/clean_fresh.rs:228-231` `Gone -> Active` revival) MUST go through ONE shared guarded helper `transition_to_live_checked(tx, id, ...)` that checks `tx.object_by_locator(&obj.type_key, &obj.locator_key)` and refuses with `BROT507` naming the occupying live `ObjectId` if another live row owns that locator!
6. **Dedicated `already-gone` convergence contract (Proposal `#3`):**
   - `brot object clean` introduces a dedicated `CleanOutcomeKind::AlreadyGone` path intercepting **both**:
     - Entry path A: stored `Status::Gone` with `observed_state == Absent && observed_confidence == Some(Verified) && ledger_state == None` in Stage 1 (`pipeline.rs:118-162`; explicitly excludes `ledger_state == Abandoned` where existence is `unknown`), AND
     - Entry path B: freshly vanished target detected in Stage 2 (`clean_fresh.rs:274-336`, replacing `BROT502` on positively confirmed absence; if `is_pending_unverified_close()`, routes through `confirm_unverified_close` above).
   - Eligibility guardrails: positive absence proof only (never `unknown`), zero remaining physical/remote effects (excludes stale Git worktrees with administrative entries, cloud objects with `--check-command`, and objects with unresolved blockers / `keep` / unmet validation gates unless eligible via P36 Q1 auto-reconciliation; real `GitTrackingRefPrune` executes as a real effect rather than zero-effect `already-gone`). **Blocker re-evaluation on Stage 1 `Gone` (`evaluate.rs:32-33,320-322`, `clean_fresh.rs:162-188`, `clean/pipeline.rs:1446-1467`):** because `evaluate::evaluable(status)` normally excludes `Status::Gone`, the dedicated `already-gone` Stage 1 path MUST explicitly re-evaluate ALL `Open` and `Satisfied` checked blockers using the exact Stage 2c + Stage 7 rule: re-evaluating local/PR/`object-cleaned` blockers (where `object-cleaned` returns `Tri::FalseBecause` on unverified dependencies), NEVER executing external `cloud-gone` `--check-command` during `object clean`, and honoring strictly **`UNEVALUATED_FRESH_FOR` (10 minutes / 600s, `clean/pipeline.rs:1446`, `clean/tests.rs:1650-1671`)** on stored `Satisfied` `cloud-gone` blockers (an 11-minute result refuses without override; `brot sweep`'s 15-minute window stays unchanged outside `object clean`), refusing convergence if any blocker is `Open` or reopened!
   - Execution contract: `--dry-run` stays 100% read-only and previews `outcome: "already-gone"` with a deterministic `plan_fingerprint`; real execution takes the object advisory lock, re-verifies absence live, enforces `(object_id, revision)` CAS and eligibility/policy checks, transitions `ledger_state = 'disposed'`, writes one `Action::Clean` audit entry (`{"outcome":"already-gone"}`), and exits `0`. `brot sweep` retains its distinct `SweepVerdict::Reconciled` vs. `SweepVerdict::Swept` local and remote outcomes (`status_sweep.rs:3640-3667,3750-3802`).

### 2.3 Locator Uniqueness, Multi-Lifetime Lookup, Atomic Restore Reservation, and Purge Safety (`Q2.A` / `#11B`)

`Migration 16` drops table-wide `UNIQUE(type, locator_key)` on `objects` and creates:
- **Partial unique index on live locator owners:**
  ```sql
  CREATE UNIQUE INDEX objects_live_locator
    ON objects(type, locator_key)
    WHERE status NOT IN ('cleaned', 'gone', 'quarantined');
  ```
- **Non-unique history index for fast multi-lifetime lookup:**
  ```sql
  CREATE INDEX objects_locator_history
    ON objects(type, locator_key, id DESC);
  ```

**1. Live vs. historical store lookups:**
- **`StoreRead::object_by_locator(type_key, locator_key)`** queries `WHERE type = ?1 AND locator_key = ?2 AND status NOT IN ('cleaned', 'gone', 'quarantined')` (hitting `objects_live_locator`). Returns `Some(row)` only for the unique live locator owner, else `None`.
- **`StoreRead::objects_by_locator_all(type_key, locator_key)`** queries `WHERE type = ?1 AND locator_key = ?2 ORDER BY id DESC` (hitting `objects_locator_history`).
- **PR canonical-alias lookup (moved to engine `service/pr_alias.rs`):** Split into `live_pr_aliases(r, canonical_key)` (live rows only, for `register`, `guard`, `close`, and `clean` ambiguity checks) and `all_pr_aliases(r, canonical_key)` (including terminal PR rows, for P34 terminal PR hook non-revival and `doctor` reporting).

**2. Registration & revival rules (`Services::record_registration`):**
- **Case A — A live row exists (`active` | `blocked` | `keep` | `cleaning`):**
  - `cleaning` (`claiming` or `restoring`) -> refuse `BROT508`.
  - **Live row with `is_pending_unverified_close()` (non-PR):** Treat as an in-place **revival reset** that:
    - **Preserves `intent`** (if the row is `pinned`, it MUST stay `pinned` — a low-trust re-registration can never silently unpin, honoring `service.rs:1485-1487`).
    - **Increments `objects.lifetime += 1` exactly once BEFORE inserting the new registration** (because a pending close never entered `Cleaned`, `lifetime` did not yet increment; incrementing here preserves `store/contract.rs:1595-1614` so a prior session's next hook cannot coalesce across the pending close — verified by a two-session regression test).
    - Resets `creation_sha = req.creation_sha`, `creation_proving = req.creation_proving`, `observed_*` per 3-state `OnDisk`, clears `close_*` metadata, and applies low-trust `ValidationReason::Revived` so re-registering a recreated resource over a pending unverified close never inherits stale provenance or `needs_validation = 0`.
    - For `type_key == "pr"` on `Source::Hook`, keep P34 non-revival (do not clear pending close metadata or increment `lifetime` on a repeated PR hook observation).
  - Ordinary live row -> idempotent registration / P34 hook coalescing (unchanged).
- **Case B — No live row exists; inspect the NEWEST row returned by `objects_by_locator_all` (`first()`, ordered `id DESC`, or `all_pr_aliases` for PRs):**
  - **Terminal PR non-revival (P34 `F14`):** For `type_key == "pr"` and `actor.source == Source::Hook`, if the newest PR row is terminal `cleaned`/`gone` with zero held recovery, attach/coalesce on that existing PR row without reviving or creating a duplicate PR object.
  - **Revive newest terminal row (when zero recovery is held on it):** If the **newest** row is `cleaned` or `gone` AND holds zero `held` `quarantine_items`, zero `held` `backup_refs`, and (for local branches) zero eligible unpurged pre-v8 `action_log` backup refs (`quarantine.rs:1083-1124` — considering a pre-v8 `action_log` backup ref on `obj_id` eligible ONLY when BOTH: (a) NO `backup_refs` row on **any** object in **any** state already tracks the same `(repo_common_dir, ref_name)`, AND (b) NO `action_log` entry on `obj_id` with `id > clean_action.id` carries `detail.backup_ref_detached == true` for that `(repo_common_dir, ref_name)`, so pruning a historical `hist_id` never resurrects the pre-v8 fallback!), revive that newest row (even if an **older** historical row at the same locator is still `quarantined` — the older quarantined `ObjectId` remains completely independent and untouched!). Revival resets:
    - `intent = 'ephemeral'` (so a verified hook close bypassing `keep` followed by re-registration yields `active`, never `keep`).
    - `ledger_state = 'none'`, clearing `close_*` metadata.
    - Plane 2 observations using the 3-state `OnDisk` enum (`Present` | `Missing` | `NotAPath` from `clean/deny.rs:412-430`) stored on `Prepared`: set `observed_state = 'exists', observed_confidence = 'verified'` ONLY when `on_disk == OnDisk::Present` (or positive Git existence check); for `OnDisk::Missing` or `OnDisk::NotAPath`, set `observed_state = 'unknown', observed_confidence = NULL`. Set `observed_fingerprint = req.creation_sha`, `observed_reason = NULL`, `observed_at = now`.
    - **Do NOT double-increment `objects.lifetime`** (P34 already incremented `lifetime` once upon entering terminal/quarantined state).
    - Apply source-dependent validation (`ValidationReason::Revived` on low-trust sources) and re-derive `status`.
  - **Otherwise — insert a brand-new live `ObjectId`:** If no prior row exists, OR the newest row is `quarantined`, OR the newest row holds any `held` `quarantine_items`/`backup_refs` or unpurged pre-v8 branch backup ref, **ALWAYS insert a brand-new live `ObjectId`** (`ledger_state = 'none'`, `intent = 'ephemeral'`). Quarantined/backed-up `ObjectId`s are never modified or given new registrations.
- **`doctor --discover` (`doctor.rs:1170-1206`):** Uses live `object_by_locator`, so a recreated branch or worktree whose prior `ObjectId` is quarantined or cleaned is cleanly discovered as untracked (covered by regression tests).

**3. Atomic transactional restore reservation & per-variant crash recovery across ALL 5 restore variants:**
All five restore paths in `crates/core/src/service/quarantine.rs` (file/dir, worktree archive, worktree backup ref, local branch, remote branch — plus pre-v8 action-log branch backup refs) MUST execute a 3-phase protocol:
- **Phase R1 — Transactional locator reservation (`BEGIN IMMEDIATE`, BEFORE any filesystem rename or Git push):**
  1. Acquire the object advisory lock for `obj_id`.
  2. Verify target object and recovery row eligibility: for `quarantine_items` restores, require `obj.ledger_state == 'quarantined'`, `state == 'held'`, `destroy_started_at IS NULL`, and `restore_started_at IS NULL`; for standalone `backup_refs` restores, require `obj.ledger_state == 'disposed'`, `state == 'held'`, and `restore_started_at IS NULL` (`backup_refs` has no `destroy_started_at` column). (For a legacy pre-v8 action-log branch backup ref at `quarantine.rs:1094-1124`, require `obj.ledger_state == 'disposed'` AND BOTH fallback guards: (a) NO `backup_refs` row on **any** object in **any** state tracks the same `(repo_common_dir, ref_name)`, AND (b) NO `action_log` entry on `obj_id` with `id > clean_action.id` carries `detail.backup_ref_detached == true` for that `(repo_common_dir, ref_name)`. When eligible, materialize a `held` `backup_refs` row in this same transaction so crash recovery is durable. Mandatory regression fixtures: clean `backup-ref` -> revive -> Step 3b move to `hist_id` -> `mark-cleaned <old_id>` -> `restore <old_id>` refuses `BROT301`, AND after `restore`/`purge` + `db prune` of `hist_id`, `restore <old_id>` STILL refuses `BROT301`.)
  3. Check `tx.object_by_locator(&obj.type_key, &obj.locator_key)` -> if another live object `obj_other != obj.id` holds the slot, refuse `BROT507` naming `obj_other`.
  4. Stamp `restore_started_at = now` on `quarantine_items` or `backup_refs` AND set `obj.ledger_state = 'restoring'` (`derive_status` -> `Status::Cleaning`). SQLite's `objects_live_locator` partial unique index atomically claims `(type, locator_key)` BEFORE any external mutation runs.
- **Phase R2 — External effect:** Perform existing exclusive filesystem rename / worktree restore / atomic Git ref creation / `--force-with-lease` remote push. Any concurrent `register`, revival, second `restore`, or hook close (`close.rs:974-993`) sees `obj` in `ledger_state = 'restoring'` (`Status::Cleaning`) and is atomically refused/skipped (`BROT508` / skipped).
- **Phase R3 — Finalization (`BEGIN IMMEDIATE`):** Mark `quarantine_items.state = 'restored'` (or `backup_refs.state = 'restored'`), set `ledger_state = 'none'`, `observed_state = 'exists'`, `observed_confidence = 'verified'`, `observed_at = now`, re-derive `status` (`active` or `blocked`), and log `Action::Restore`. Finalization cannot collide on `objects_live_locator` because `obj` already owns the slot from Phase R1. For Git restores, delete consumed local backup refs best-effort **after** Phase R3 commits (`quarantine.rs:1158-1213`).
- **Failed restore rollback:** If Phase R2 fails before mutating external state (or crash recovery rolls back), clear `restore_started_at = NULL` and restore `ledger_state = 'quarantined'` (for `quarantine_items`) or `'disposed'` (for `backup_refs`) **WITHOUT incrementing `objects.lifetime`**. Update the `lifetime` increment SQL (`src/sqlite.rs:1451-1456`) to check BOTH `status` AND `ledger_state` (`ledger_state != 'restoring'`, incrementing ONLY on transitions from live non-restoring states into `Cleaned|Gone|Quarantined`). If a rolled-back legacy `quarantined` row still carries un-migrated pre-v16 post-hold registrations (Section 2.4 Step 3), run the post-hold split helper inside the rollback transaction once the live locator slot is freed.
- **Per-variant crash recovery (`doctor --fix` / `restore_crashed`):** Dispatched on `ledger_state == Restoring` before `Status` in `clean/recovery.rs` (`record.json` in `clean/quarantine/record.rs:58-69` stores no `FileId`; worktree archive restore in `worktree_archive.rs:726-849` runs 5 non-atomic steps; Git restores delete backup refs only after Phase R3):
  - *File / directory (`quarantine_items` with `attempt_token`/`record.json`):* `attempt/item` payload still present and `original_path` absent -> safe rollback to `quarantined` (`restore_started_at = NULL`, no `lifetime` increment); `attempt/item` payload absent (with valid `record.json` attempt dir) and `original_path` present -> finish Phase R3; otherwise fail closed in `restoring` and preserve `restore_crashed` abandonment/revalidation rules (`quarantine.rs:1441-1472`, `recovery.rs:322-369`).
  - *Worktree archive (`quarantine_items` + `backup_refs`):* worktree absent from disk and `git worktree list` while archive bundle is intact -> safe rollback to `quarantined` (`restore_started_at = NULL`, no `lifetime` increment). If the worktree already exists on disk or in `git worktree list`, **never auto-finalize on `HEAD` alone**: fail closed in `restoring` and instruct the operator: *"inspect or remove the partial worktree at `<path>`, run `brot doctor --fix --object <id>` to roll back the interrupted restore, and then retry `brot object restore <id>`"* (so `restore_started_at` is cleared before retrying Phase R1!).
  - *Worktree backup-ref (`backup_refs`, `quarantine.rs:999-1052`):* finish Phase R3 ONLY when BOTH the clean worktree checkout exists at exact `primary.sha` AND every held private `backup_refs` row's target ref (`refs/<rest>`) exists at its exact `sha` (then delete local backup refs best-effort); if the worktree is absent from disk and `git worktree list` and all held `backup_refs` still point to their recorded `sha`s -> roll back to `disposed` (`restore_started_at = NULL`, no `lifetime` increment); otherwise fail closed in `restoring` and report operator recovery (remove partial worktree -> `brot doctor --fix --object <id>` -> retry `brot object restore <id>`).
  - *Local branch / remote branch (`backup_refs`):* target ref exists at exact `backup_refs.sha` -> finish Phase R3 (then delete local backup ref best-effort); target ref is absent and local `backup_refs.ref_name` still points to `backup_refs.sha` -> roll back to `disposed` (`restore_started_at = NULL`, no `lifetime` increment); otherwise fail closed in `restoring` and report operator recovery (`BROT507`/manual inspection).

**4. Quarantine & backup-ref purge safety, and `db prune` pre-v8 backup protection:**
- Because `v16` never attaches post-hold registrations to a quarantined object, `quarantine::purged_tx` (`quarantine.rs:1895-1957`) ALWAYS transitions the purged `ObjectId` to `ledger_state = 'disposed'` (`Status::Cleaned`) and **never** reactivates it onto `(type, locator_key)`.
- **`backup_refs` purge ownership, ABA non-reuse, & restore-in-progress guard (`quarantine.rs:1743-1768`, `dbio.rs:50-57`, `sqlite.rs:1957-1970`):** Add `"backup_refs"` to `dbio::ID_TABLES` (retiring `meta['id_floor.backup_refs']` on `db prune` and allocating new `backup_refs.id` strictly above `id_floor.backup_refs` in `SqliteStore` and `InMemoryStore`, zero schema change — preventing `backup_refs.id` ABA reuse after detach -> purge -> `db prune`). In addition, inside `quarantine purge` while holding `LockName::Object(id)`, re-read the `backup_refs` row and require ALL FOUR before deleting the Git ref: (a) `current.object_id == id`, (b) immutable identity match (`current.repo_common_dir == candidate.repo_common_dir && current.ref_name == candidate.ref_name && current.sha == candidate.sha`), (c) `current.state == BackupRefState::Held`, AND (d) `current.restore_started_at.is_none()`. Because runtime detachment also acquires `LockName::Object(src_id)`, purge and detach serialize cleanly (mandatory regression fixtures verifying both detached/restoring skip AND detach -> purge -> `db prune` -> fresh backup non-reuse!).
- **`db prune` pre-v8 backup protection (`crates/core/src/dbio.rs:379-385,481-499`):** Apply the exact same pre-v8 local-branch backup eligibility guard (unpurged pre-v8 `Action::Clean` backup ref with no tracked `backup_refs` row on any object and no `backup_ref_detached` action on that object) inside `db prune`'s protected-object set alongside tracked `held` `backup_refs`, so `db prune` never orphans a genuine pre-v8 backup (mandatory regression fixture!).

### 2.4 Single Front-Loaded Schema Migration (`Migration 16`) & Version-Aware `db import` (`ROWS_FIT_FROM = 1`)

Link 1 (`L1A-SCHEMA`) ships **Migration 16 (`src/migrations/016_three_plane_and_harness_text.sql` + migration hook `migrate_v16_sqlite`)** as the **sole schema migration** for the entire redesign, following SQLite's documented 12-step table-rebuild procedure (`foreign_keys = OFF`, `PRAGMA foreign_key_check` before commit, preserving all append-only triggers and existing named indexes):

1. **Rebuild `objects` table:**
   - Remove table-wide `UNIQUE(type, locator_key)`.
   - Keep all `v15` columns (`close_prior_status` continues accepting historical `'ready'`), and add the 7 plane columns with `ROWS_FIT_FROM = 1`-compatible defaults and an explicit SQLite three-valued-logic-safe `CHECK`:
     ```sql
     intent               TEXT NOT NULL DEFAULT 'ephemeral'
                            CHECK (intent IN ('ephemeral', 'pinned')),
     observed_state       TEXT NOT NULL DEFAULT 'unknown'
                            CHECK (observed_state IN ('exists', 'absent', 'unknown')),
     observed_confidence  TEXT
                            CHECK (
                              (observed_state = 'unknown' AND observed_confidence IS NULL)
                              OR (observed_state IN ('exists', 'absent')
                                  AND observed_confidence IS NOT NULL
                                  AND observed_confidence IN ('verified', 'unverified'))
                            ),
     observed_fingerprint TEXT,
     observed_reason      TEXT,
     observed_at          TEXT,
     ledger_state         TEXT NOT NULL DEFAULT 'none'
                            CHECK (ledger_state IN ('none', 'claiming', 'restoring', 'quarantined', 'disposed', 'abandoned'))
     ```
   - Indexes on `objects`:
     - Preserve: `objects_status`, `objects_close_unverified`, `objects_close_bypass`, `objects_repo_common_dir`.
     - Add:
       - `objects_live_locator` (unique partial: `ON objects(type, locator_key) WHERE status NOT IN ('cleaned', 'gone', 'quarantined')`).
       - `objects_locator_history` (nonunique: `ON objects(type, locator_key, id DESC)`).
       - `objects_unverified_absent` (partial: `ON objects(observed_state, observed_confidence, updated_at) WHERE observed_state = 'absent' AND observed_confidence = 'unverified' AND ledger_state = 'none'`).
       - `objects_live_status` (partial: `ON objects(status, type) WHERE status NOT IN ('cleaned', 'gone', 'quarantined')`, used by filtered store queries in `guard.rs` and `close.rs` to eliminate full-table scans, Proposal `#2`).
2. **Add `restore_started_at TEXT` to `backup_refs`:**
   - Strictly additive nullable column (`ALTER TABLE backup_refs ADD COLUMN restore_started_at TEXT;`), preserving `ROWS_FIT_FROM = 1`.
3. **Rebuild `sessions` table (`#8`, `#9` multi-instance support):**
   - Replace closed `CHECK (harness IN (...))` with `CHECK (length(trim(harness)) > 0)` while preserving `UNIQUE (harness, harness_session_id)` and all rows.
   - **Add nullable `instance_id TEXT` column** on `sessions` + partial index `sessions_instance_cwd ON sessions(harness, instance_id, start_cwd, liveness) WHERE instance_id IS NOT NULL` so Link `L6-HOOK-V2-GEN` (`#9` `"v": 2` envelope) has SQLite-backed multi-instance / `clearedFrom` lineage storage without needing a Migration 17! (Nullable so `ROWS_FIT_FROM = 1` stays intact.)
   - In Rust (`crates/core/src/model.rs`, `crates/core/src/store/mod.rs:48`, `src/sqlite.rs:1146`, `crates/core/src/dbio.rs`, `crates/core/src/store/memory/dump.rs`), replace closed `Harness` enum deserialization across **every stored row and aggregate reader** — `SessionRow.harness`, `ActionRow.harness`, `HookEventRow.harness`, `HookEventStats` (`store/mod.rs:48`), AND `RegistrationStats.resolved` (`src/sqlite.rs:1146`) — with a validated `HarnessSlug` newtype so unknown future harness slugs round-trip intact without collapsing into `other`; resolve compiled `HarnessSpec` (`Option<&'static HarnessSpec>`) only when invoking a supported adapter.
4. **Deterministic `v15` -> `v16` migration hook (`migrate_v16_sqlite`) and legacy `v1`–`v15` `db import` backfill:**
   Both paths execute the **same shared pure normalization logic** (`SqliteStore` and `InMemoryStore` parity).
   - **Step 1 — Conservative, honest plane backfill (evaluated in exact priority order):**

     | Priority | Legacy `v1`–`v15` Row Condition | `intent` | `observed_state` | `observed_confidence` | `ledger_state` |
     |---:|---|---|---|---|---|
     | 1 | Has held `quarantine_items` (or `backup_refs`) with `restore_started_at IS NOT NULL` (even if legacy `status = 'quarantined'`) | `ephemeral` | `unknown` | `NULL` | `restoring` |
     | 2 | `status = 'cleaning'` with `clean_claims.prior_status = 'gone'` | `ephemeral` | `absent` | `verified` | `claiming` |
     | 3 | `status = 'cleaning'` (otherwise, incl. pre-v4 orphaned without claim row) | `ephemeral` | `unknown` | `NULL` | `claiming` |
     | 4 | `status = 'quarantined'` (no in-flight `restore_started_at`) | `ephemeral` | `absent` | `verified` | `quarantined` |
     | 5 | `status = 'keep'` | `pinned` | `unknown` | `NULL` | `none` |
     | 6 | `status = 'cleaned'`, `close_verified = 'unverified'` AND an explicit disposing `Action::CleanManual` (`detail.verified != "exists"`, excluding refused `BROT503` probes at `service.rs:1738-1755,1811-1818`) or non-released `Action::Clean` (`MarkOnly`) exists with `action_log.id` newer than the latest `Action::CleanHook` (ordered action evidence — independent of object type!) | `ephemeral` | `unknown` | `NULL` | `disposed` |
     | 7 | `status = 'cleaned'`, `close_verified = 'unverified'` (latest close was hook-only `Action::CleanHook` with no subsequent manual/clean disposal) | `pinned` if `close_prior_status = 'keep'` else `ephemeral` | `absent` | `unverified` | `none` |
     | 8 | `status = 'cleaned'`, `close_verified = 'verified'` | `ephemeral` | `absent` | `verified` | `disposed` |
     | 9 | `status = 'cleaned'`, `close_verified IS NULL` (manual/clean/purge) | `ephemeral` | `unknown` | `NULL` | `disposed` |
     | 10 | `status = 'gone'` AND latest recovery action explicitly declared loss via `--assume-lost` (`action = 'doctor-fix'` with `detail.assume_lost = true` where the object matches EITHER `action_log.object_id` OR an element of `detail.members[]`, covering group `--assume-lost` at `recover.rs:1025-1050` — NOT ordinary `quarantine_items.state = 'abandoned'` from a released pending claim at `clean_tx.rs:208`) | `ephemeral` | `unknown` | `NULL` | `abandoned` |
     | 11 | `status = 'gone'` (otherwise) | `ephemeral` | `absent` | `verified` | `none` |
     | 12 | `status IN ('ready', 'active', 'blocked')` (conservative: historical `ready` supplies no fresh existence proof) | `ephemeral` | `unknown` | `NULL` | `none` |

   - **Step 2 — Recover validation provenance on unverified closes:** For every row backfilled to `is_pending_unverified_close()`, inspect the latest `clean-hook` entry in `action_log` ordered by `id DESC` and restore `needs_validation` and `validation_reason` from `detail.prior_needs_validation` / `detail.prior_validation_reason`. When absent or ambiguous, fall back conservatively using local `registrations`, `Action::Validate`, and `Action::Import` (`effective_validation_reason`), preserving `ValidationReason::Imported` restrictions and gating ambiguous rows (`needs_validation = 1`).
   - **Step 3 — Split legacy post-hold quarantine registrations, legacy held `backup_refs` generations, notes, blockers, inbound dependencies, and session scope** *(all newly allocated `new_id` / `hist_id` rows during `db import` MUST allocate strictly above `meta['id_floor.objects']` so pruned IDs stay retired)*:
     - **3a. Quarantined rows with post-hold registrations:** For every `quarantined` row (`old_id`, excluding `restoring`, which runs this same split helper upon rollback if its interrupted restore rolls back to `quarantined`) whose held `quarantine_items` row has newer registrations (`contained::recorded_after_hold` ordered by `action_log.id > hold_clean_action_id`):
       1. Allocate a fresh live `ObjectId` (`new_id`) at `(type, locator_key)` (only if no live row already occupies it) carrying `ledger_state = 'none'`, `intent = 'ephemeral'`, `observed_state = 'unknown'`, `observed_confidence = NULL`, `lifetime = 1` (or `max(moved_reg.lifetime, 1)`), and conservative `needs_validation` / `ValidationReason::Revived` derived from the post-hold registrations' sources.
       2. Reassign post-hold `registrations` rows (aligning every moved row's `registrations.lifetime = new_id.lifetime` so moved rows match `new_id`'s current live generation and can never coalesce across a subsequent lifetime, `sqlite.rs:1424`, `service.rs:1126`), post-hold `notes` rows (created at/after the post-hold registration action), and post-hold `blockers` rows on `old_id` (whose `Action::BlockerAdd` has `action_log.id > hold_clean_action_id`, including blockers created in the same `register` transaction at `service.rs:1271-1291`) from `old_id` to `new_id`.
       3. **Repoint post-hold inbound dependencies from other objects:** In the same transaction, update any inbound `blockers` row (`condition = 'object-cleaned'`, `reference = old_id`) whose `Action::BlockerAdd` has `action_log.id > hold_clean_action_id` and any inbound `object_links` row (`dst = old_id`) whose creating `Action::Link` has `action_log.id > hold_clean_action_id` **AND `detail.added == true`** (`service.rs:1555-1562`, ignoring duplicate no-op `added: false` link logs!) to reference `new_id` instead of `old_id` (so purging `old_id` never falsely unblocks a dependent of the recreated file). Inbound `blockers` and `object_links` created **before** `hold_clean_action_id` stay on `old_id`. (Covered by a mandatory regression fixture purging `old_id` and asserting post-hold dependents stay blocked!)
       4. Preserve append-only `action_log` immutability, D-21 session scoping (`src/sqlite.rs:1026-1033`), local-vs-imported registration provenance (`service/cloud.rs:106-111,149-169`), AND strict live ownership (`scope::object_owners` at `scope.rs:264-291` AND `scope::inferred_only` at `scope.rs:172-196`): **BEFORE moving any registration, classify each registration on `old_id` via `cloud::local_registration_ids`**. Append **one synthetic `Action::Register` row per moved post-hold `RegistrationRow`** on `new_id`, populating all required non-null columns (`ts` from the moved registration's `created_at`, `session_id` from the moved registration, `trust` from the moved registration's `source`, `hostname` and `os_user` copied from the matching pre-v16 `Action::Register` row with `"migration"` fallback, **`machine_id` set to `meta['machine_id']` ONLY when `cloud::local_registration_ids` classified that registration as local, and otherwise set to the non-matching sentinel `"imported-migration-16"`** so imported and pre-import same-machine registrations can never be promoted to local, `brot_version` = current binary version, and `detail: {"registration": "<moved_reg_id>", "migrated_from_quarantined": old_id, "migration": 16}`). Update **both** `scope::object_owners(r, id)` and `scope::inferred_only(r, session)` in two ways: (a) an `Action::Register` entry carrying `detail.registration` attributes ownership to `id` ONLY when that registration ID still exists in `r.registrations(id)` (while `Action::Adopt` and synthetic `Action::Register` entries without `detail.registration` continue attributing ownership normally), AND (b) restrict the synthetic-test `owners.is_empty()` non-scoping-action fallback (`scope.rs:282-289`, `179-189`) ONLY to objects that have zero `registrations` rows AND zero `Action::Register`/`Action::Adopt` history.
       5. Leave `old_id` strictly in `ledger_state = 'quarantined'` with zero post-hold reactivation.
     - **3b. Universal legacy `v15` held `backup_refs` separation by recovery generation:** Enforce the universal `v16` invariant that **every unlinked held `backup_refs` generation belongs to its own dedicated `disposed` `ObjectId`** (while archive-linked `backup_refs` with `quarantine_item_id` matching an active `held` `quarantine_items` row remain attached to that `quarantined`/`restoring` `ObjectId`). Scan **ALL** objects holding `backup_refs` with `state = 'held'` across every backfilled plane state (`none` live AND `gone`, `claiming`, `quarantined`, `restoring`, `disposed`, `abandoned`), grouped by **recovery generation** (each standalone branch `backup_refs` row is one generation; each worktree backup-ref clean groups its primary ref `refs/brot/backup/<id>/<k>` together with its sibling `.private/...` refs sharing `<k>`):
       - Any generation whose `quarantine_item_id` points to an active `held` `quarantine_items` row on that `ObjectId` stays on that `ObjectId`.
       - Whenever Step 3b (or runtime detach on false-close reopen / `--assume-lost`) moves an unlinked held backup-ref generation off `src_id` onto a dedicated historical `disposed` `ObjectId` (`hist_id`, `ledger_state = 'disposed'`, `observed_state = 'unknown'`, `observed_confidence = NULL`, `status = 'cleaned'`, same `(type, subtype, locator_key, locator_json, repo_common_dir)`): (1) **clear `backup_refs.quarantine_item_id = NULL`** on every moved row (preventing FK constraint failures at `src/dbio.rs:239-240` if `src_id`'s abandoned/restored/purged `quarantine_items` row is later pruned!), AND (2) **append one `Action::DoctorFix` entry on `src_id`** with `detail: {"backup_ref_detached": true, "repo_common_dir": "<dir>", "ref_name": "<ref>", "to": "obj_<hist_id>"}` (populating all non-null `action_log` columns cleanly) so the pre-v8 fallback exclusion survives even after `hist_id` is pruned!
       - On a `disposed` `ObjectId` (`ledger_state == 'disposed'`) with zero active `quarantine_items`, keep its **newest** unlinked held generation on that `ObjectId` (clearing any stale non-held `quarantine_item_id = NULL` if it pointed to an abandoned/purged/restored row on another object) and move each **older** unlinked held generation onto its own dedicated `hist_id`.
       - On **ANY OTHER** `ObjectId` (`ledger_state IN ('none', 'claiming', 'quarantined', 'restoring', 'abandoned')` — covering live rows, `gone` rows, `claiming` rows, AND quarantined/restoring worktrees retaining older unlinked standalone backup generations at `quarantine.rs:812-830`), move **EVERY** unlinked held backup-ref generation (`quarantine_item_id IS NULL` or != active held quarantine item) onto its own dedicated `hist_id`. Consequently, in `v16`, standalone `backup_refs` restores occur strictly on `disposed` rows (rolling back to `disposed`), while archive-linked restores occur strictly on `quarantined` rows (rolling back to `quarantined`), and moving or later pruning `hist_id` can never re-enable a pre-v8 fallback on `src_id`.
   - **Step 4 — Recompute derived `status` from actual open blockers:** For every row, count `SELECT COUNT(*) FROM blockers WHERE object_id = objects.id AND state = 'open'` and persist `(status, status_reason) = derive_status(...)`.
5. **Version-aware `db import` order, validation & alias metadata rebuild:**
   - Pass `schema_version` into `validate_import_tables` (`crates/core/src/dbio.rs`): relax harness allowlist to `HarnessSlug` across all versions, allow multi-lifetime duplicate `(type, locator_key)` for `schema_version >= 16` (requiring at most one derived live row per `(type, locator_key)` independent of JSON row order), and never invoke v15-only single-locator validation inside `rekey_v14` (`dbio.rs:1763`) on `>= 16` imports.
   - **Exact `db import` execution order (`service/db.rs`):**
     1. Validate import tables (`validate_import_tables(tables, schema_version)`).
     2. If `schema_version < 14`: run `rekey_v14` PR normalization.
     3. If `schema_version < 16`: run shared `backfill_v16_planes` Steps 1–4.
     4. If `schema_version >= 16`: validate all 7 plane columns + M6 CHECK invariant + `derive_status` agreement + cross-table integrity across `objects`, `blockers`, `clean_claims`, `quarantine_items`, and `backup_refs` in **both** `SqliteStore` and `InMemoryStore`.
     5. **AFTER Step 3**, run the P36 imported-row provenance pass (`service/db.rs:137-162`, stamping `ValidationReason::Imported` so Step 2 can never overwrite `imported` with `hook-capture`).
     6. **On EVERY import (`v1`–`v15` AND `>= 16`)**, scan imported PR rows (live and historical) and reconstruct `meta['rekey.v14']` (`skipped_collisions` / non-canonical alias flag) whenever any non-canonical PR row exists, so protected PR alias detection never silently disables after export/import.
   - `InMemoryStore` (`crates/core/src/store/memory.rs` + `memory/dump.rs`) enforces the identical live-locator partial uniqueness constraint on inserts and plane/status transitions.
   - Keep `ROWS_FIT_FROM = 1`. Replace the synthetic version-relabeling test (`tests/integration/db.rs:419-443`) with authentic `v1`–`v15` schema fixtures and `v16` multi-lifetime round-trip fixtures.

---

## 3. Decision Part B: Internal `libbrot` Core Crate Boundary (`libghostty` Playbook)

### 3.1 Target Internal Architecture

We establish clean, enforceable internal Rust boundaries **without** freezing an external C-ABI or IPC protocol until a concrete second embedder exists:

```text
+-------------------------------------------------------------------------+
| [F] bitrot-sanitation (binary facade: main.rs, SqliteStore, OS adapters,|
|     DigestPort + FsAtPort::file_digest with sha2)                       |
+-------------------------------------------------------------------------+
       |                        |                        |
       v                        v                        v
+--------------+        +------------------+     +------------------------+
| [C] crates/  |        | [S] crates/setup |     | (OS adapters implement |
|     cli      |------->| (NEW in Phase 1) |     |  ports from core/setup)|
|  (clap, UI,  |        |  install/status/ |     +------------------------+
|   JSON "v")  |        |  uninstall/print,|
+--------------+        |  json_hooks,     |
       |                |  SkillInstallPort|
       |                |  FakeSkillInstall|
       |                |  receipts + sha2 |
       |                +------------------+
       |                        |
       v                        v
+-------------------------------------------------------------------------+
| [E] crates/core (internal libbrot core, pure allowlist: 5 crates only)  |
|   |-- engine boundary (ZERO imports from integrations below):           |
|   |   model (incl. rule-action value enums), status (3-plane), error,   |
|   |   context, ports (core + DigestPort), types (ObjectType + pr),      |
|   |   checks, clean (incl. canonical fingerprint bytes + Q3.B policy),  |
|   |   cloud, store (core + core contract suites), dbio, fs_contract,    |
|   |   config (pure parsed structs), service/{pr_alias,clean,clean_tx,   |
|   |   clean_fresh,status_sweep,reconcile,evaluate,scope,liveness,       |
|   |   quarantine,recover,db,cloud,doctor_core}                          |
|   |-- service.rs (explicit composition-root exemption declaring mods)   |
|   `-- integrations boundary (one-way seam -> engine only):              |
|       harness_spec, session_env, hook (v1/v2), recognize, rules (incl.  |
|       runtime rule eval methods), harness_config (incl.                 |
|       HarnessConfigPort, FakeHarnessConfig, IntegrationReport), static  |
|       skill::catalog + asset generator,                                 |
|       service/{hook,guard,close,doctor_hooks},                          |
|       hook/doctor store contract suites                                 |
+-------------------------------------------------------------------------+
```

### 3.2 Concrete Enforceable Phase 1 Boundary Rules

1. **Extract `crates/setup` (`bitrot-sanitation-setup`) in Phase 1:**
   - Move `install.rs`, `json_hooks.rs`, `SkillInstallPort`, `FakeSkillInstallPort` (`fakes/skill.rs`), per-entry receipt storage (`$XDG_STATE_HOME/brot/`), `brot skill install --print`, and a frozen one-time legacy receipt migration helper (`legacy_migrate.rs`) together into `crates/setup`.
   - Keep `HarnessConfigPort`, `HookConfig`, and static catalog templates (`THIN_STUB_*`, `*_HOOKS_JSON`, `OPENCODE_BROT_JS_*`) accessible from `crates/core`. Update imports in `src/skill_install.rs` and `crates/cli/src/lib.rs`.
   - Delete the growing `HISTORICAL_CLI_STUB_SHA256` / `HISTORICAL_CLI_OPENCODE_JS_SHA256` release-history pattern and the 130-line hand-rolled FIPS-180-4 SHA-256 implementation. Use the standard `sha2` crate **strictly restricted to `crates/setup` and the root facade `bitrot-sanitation`** (`deny.toml` `wrappers = ["bitrot-sanitation-setup", "bitrot-sanitation"]`, keeping `crates/core` strictly at its 5-crate allowlist).
   - **Safe one-time legacy migration (`Q6.B`):** `legacy_migrate.rs` retains a frozen, non-growing check for pre-receipt `v0.11.0` unmanaged stubs/hooks (plus plugin-owned `THIN_STUB_PLUGIN_MD` protection) solely to bootstrap per-entry receipts on first run without ever clobbering user-edited or plugin-owned files (`tests/integration/cli_skill.rs:2678-2739`). Going forward, ownership is determined strictly by receipt digest (`sha2`), never commit-hash arrays.
2. **Eliminate ALL engine -> integration leakage and enforce it mechanically:**
   - Move canonical PR URL normalization and live/historical PR alias resolution (`canonical_pr_url`, `live_pr_aliases`, `all_pr_aliases`) out of `service/guard.rs` into `engine` (`crates/core/src/types/pr.rs` + `crates/core/src/service/pr_alias.rs`), updating ALL callers: `clean/pipeline.rs:516-525,1092-1105`, `service/reconcile.rs:1322,1332`, `service/clean_fresh.rs:440`, and `service/doctor.rs:890`.
   - Break ALL remaining verified `engine -> integrations` edges:
     - Move ALL pure rule-config data types and limits imported at `config.rs:17-22` (`CaptureRuleAction`, `CloseRuleAction`, `GuardRuleAction`, `RuleFamily`, `RuleDefault`, `CustomCaptureRule`, `CustomCloseRule`, `CustomGuardRule`, `CustomGuardAction`, `CustomGuardTarget`, `CustomLocatorSource`, and `MAX_CUSTOM_*` constants) into `model` / `config` (engine), and move runtime rule lookup & evaluation methods (`GuardConfig::effective_rule` at `config.rs:901`, `CloseConfig::is_active` at `config.rs:1150`, `RecognizeConfig::effective_rule`) into `rules.rs` (integrations), validating config rule keys via a callback supplied from `integrations` at config-load time so `config.rs` has ZERO imports from `crate::rules`.
     - Move `HarnessConfigPort` out of `ports.rs` and `FakeHarnessConfig` out of `fakes.rs:774-806` into `harness_config.rs` (integrations). Keep `context.rs` in `engine` using `HarnessSlug` and data-driven env-var resolution without importing `crate::hook` or `crate::harness_config`.
     - Move hook/doctor store contract suites (`store/contract.rs:2725-2726` hook block, `store/contract/doctor.rs:8`) to the integrations side (or `integrations/contract_tests.rs`).
     - Split `service/doctor.rs` into `doctor_core` (engine) and `doctor_hooks` / `IntegrationReport` (integrations), composed at the CLI/facade boundary.
   - Add an automated internal source-import check inside `tests/integration/workspace_edges.rs` covering the **complete** `engine` module set (`model`, `status`, `error`, `context`, `ports`, `types`, `checks`, `clean`, `cloud`, `store`, `dbio`, `fs_contract`, `config`, and core `service/*` excluding `service/{hook,guard,close,doctor_hooks}` and explicitly exempting the `service.rs` module-declaration composition root) and failing CI if ANY engine file imports from the complete `integrations` set (`crate::harness_spec`, `crate::session_env`, `crate::hook`, `crate::recognize`, `crate::rules`, `crate::harness_config`, `crate::skill`, `crate::service::{hook,guard,close,doctor_hooks}`).
3. **Update workspace graph, `deny.toml`, `justfile`, and CI shards:**
   - In `tests/integration/workspace_edges.rs`, derive `workspace_names()` dynamically from `cargo metadata` (`workspace_members`) rather than a hardcoded 3-package array, asserting exact edges:
     - `bitrot-sanitation-core` -> `[]` (external allowlist remains `["jiff", "serde", "serde_json", "shell-words", "thiserror"]`)
     - `bitrot-sanitation-setup` -> `[bitrot-sanitation-core]` (external allowlist adds `sha2`)
     - `bitrot-sanitation-cli` -> `[bitrot-sanitation-core, bitrot-sanitation-setup]`
     - `bitrot-sanitation` -> `[bitrot-sanitation-core, bitrot-sanitation-setup, bitrot-sanitation-cli]`
   - Restrict `sha2` in `deny.toml` to `["bitrot-sanitation-setup", "bitrot-sanitation"]`. Keep `crates/setup` unit tests under `--workspace --lib` (and update `justfile:84-114` and `.github/workflows/ci.yml` shard commands if any new integration test binary is introduced).
4. **Shared `Q3.B` consent / fingerprint engine (via `DigestPort` + `FsAtPort::file_digest`) and strictly read-only inspection paths:**
   - Extract ONE shared canonical fingerprint serializer + `verify_expected_plan` + `Q3.B` confirmation policy evaluator in `crates/core/src/clean/policy.rs` consumed by **both** `brot object clean` and `brot sweep`.
   - **Hashing without adding `sha2` to `crates/core`:** `crates/core` produces canonical deterministic JSON bytes for the plan and passes them to a new **`DigestPort`** (`fn sha256(&self, bytes: &[u8]) -> [u8; 32]`) on `CleanPorts`, implemented in the root facade (`bitrot-sanitation`) using `sha2` (with a deterministic test implementation in `fakes`).
   - **Canonical `plan_fingerprint` inputs:** sorted target `(ObjectId, type, canonical_locator)`, delete mode, ordered planned effects, **content-hashed filesystem manifest** for file/directory/worktree roots (`clean/model.rs:405-420`: sorted relative paths, file kinds, sizes, symlink target bytes, and streaming SHA-256 content digests via `FsAtPort::file_digest` implemented in the root facade with `sha2`; unreadable entries fail closed), live Git SHAs (`HEAD`, branch tip, remote SHA), `ignored_exact` / `B1` permanent-loss ignored entries, effective `[clean] policy`, `risk_class`, collected refusals, and explicit `--override` keys (excluding wall-clock timestamps and temp paths; logged in `action_log.detail`).
   - **Newly unblocked Pass 3 sweep branches under `Q3.B` (`status_sweep.rs:1179-1250`):** Under non-TTY `--expect-plan <fp> --yes`, any Pass 3 branch that was `blocked by obj_X` during `--dry-run` and becomes newly unblocked after Pass 2 removes worktree `obj_X` is marked `SweepVerdict::Skipped` with `outcome_note: "newly unblocked after worktree cleanup; re-run 'brot sweep --dry-run' and approve updated plan"` (interactive TTY human runs retain per-item prompting via `newly_unblocked && prompted_batch_interactive`).
   - **Strictly read-only inspection paths & missing/behind schema contract:** Route ALL read/inspection commands — `object list|view`, `blocker list`, `session list|view`, `session current`, `session report`, `quarantine list`, `status`, `sweep --dry-run`, `object clean --dry-run`, `reconcile --dry-run`, and **report-only `doctor` (without `--fix`)** — through `open_read_only` (`src/sqlite.rs:497-533`) with zero DB writes and zero background worker spawns. *(Explicit requirements amendment to `FR-STAT-9`: report-only `doctor` no longer writes an `Action::Doctor` row.)*
     - On `UnmigratedStore::Missing`: return an empty report/list with exit `0` and create no DB file (Proposal `#5`).
     - On `UnmigratedStore::Behind(v)`: fail closed with `BROT501` (`ErrorCode::SchemaTooNew`, exit `5`, matching `status_sweep.rs:31-37`) and hint `"run 'brot doctor --fix' to migrate the database, then retry"` (never auto-migrating on a read command).
5. **Out-of-core harness extensibility (`#6`, `#8`, `#9`):**
   - `HarnessSpec` centralizes compiled metadata for built-in harnesses; unknown harness slugs store/round-trip via validated `HarnessSlug` (`sessions.harness TEXT`).
   - `"v": 2` structured stdin JSON hook envelope (`v`, `session`, `instance_id`, `call_id`, `cwd`, `pid`, `event`, `evidence`, `harness_fields`; keeping `v1` fallback) persists `instance_id` in `sessions.instance_id` (added in Migration 16) for SQLite-backed multi-instance / `clearedFrom` tracking, and explicitly defines deterministic pre-normalization invocation fingerprint inputs (`v`, `event`, `call_id`, canonicalized `evidence`, and structured `harness_fields` keys — preserving `H1` zero-raw-payload persistence in `hook_events.delivery_key`).
   - `bitrot-sanitation` is the single canonical source generating `bitrot-sanitation-skill`'s thin-shim bundle one-way (CI `git diff --exit-code`), replacing `compat.toml`'s `<0.12.0` hard cap with deterministic capability negotiation (`guide-v1`, `hook-v1`, required capabilities).

---

## 4. Decision Part C: Phase 2 Gating (Explicitly Deferred)

The following capabilities are **NOT** built in Phase 1 and are recorded as a gated `[?]` idea in `PROJECTS.md`:

- **External out-of-process `ObjectType` Provider Protocol** (`brot-provider-*` binaries / JSON-RPC / WASM).
- **External `libbrot` C-ABI / FFI stability guarantee.**

**Mandatory trigger gate before Phase 2 may open:**
1. **External `ObjectType` Provider Protocol:** At least **1 completed in-tree non-Git, non-filesystem `ObjectType` implementation** (for example, Lima sandbox VMs or Docker containers/volumes) MUST first ship and pass end-to-end tests, with verified evidence proving all six lifecycle verbs inside the `ObjectType` trait boundary (first consolidating `Discover`, `Snapshot`, and `Restore`, which currently live outside `crates/core/src/types/mod.rs:365-447` and `crates/core/src/service/quarantine.rs:541-581`):
   - `Discover`
   - `Fingerprint`
   - `CheckSafety`
   - `Snapshot`
   - `Delete`
   - `Restore`
2. **External `libbrot` ABI:** Triggered ONLY once a concrete second embedder outside the `brot` CLI exists.

---

## 5. Locked Owner Pre-Approvals, Threat Model & Non-Goals

All Phase 1 links and cross-model reviews (**Codex + Claude Code only; Muse is retired**) MUST honor these locked owner rulings and MUST NOT re-litigate them:

| Ruling | Locked Decision |
|---|---|
| `Q1.A` | Three-plane state model (`Intent`, `Observed Reality + Confidence`, `Execution & Undo Ledger`) with pure derived `status` + internal `libbrot` boundary (`engine` / `integrations` / `setup` / `cli`) + Phase 2 gating. |
| `Q2.A` (`11B`) | Partial unique index on live `objects` + decoupled Plane 3 recovery + atomic transactional `restoring` reservation (`backup_refs.restore_started_at`, per-variant crash recovery, `recover::Facts` dispatch) + `sessions.instance_id` in `Migration 16`, live-first `object_by_locator`, fresh `ObjectId` when newest prior row is `quarantined` or holds active/legacy recovery, and guarded `BROT507` non-live -> live helper. |
| `Q3.B` | Demote `--on-behalf-of user` to logged audit hint only (never loosens policy). Non-TTY agents satisfy confirmation policies (`confirm-batch`, `confirm-each`, `soft-risk` under `auto-low-risk`) ONLY with `--expect-plan <fp> --yes` across both `object clean` and `brot sweep` (hashed via `DigestPort` + `FsAtPort::file_digest`; deferring newly unblocked Pass 3 sweep branches for fresh approval; bare `--yes` and `--on-behalf-of user --yes` refused `BROT205`; drift refused `BROT509`), logging `caller=agent` + `plan_fingerprint` in `action_log`. *(Known accepted limit: enforces preview-first discipline and plan-drift binding, not OS-level prevention of a disobedient agent reading `<fp>` from `--dry-run`.)* |
| `Q4.A` (`10A`) | Keep all 5 `[clean] policy` levels (`confirm-each`, `confirm-batch`, `auto-low-risk`, `auto`, `direct`); freeze `UC`/`UX`/`UG` custom-rule grammar expansion. |
| `Q5.A` (`2A`) | All read commands (including report-only `doctor`, amending `FR-STAT-9`) open read-only (`Missing` -> empty+exit 0; `Behind` -> `BROT501` exit 5) with zero DB writes and zero background workers. Default `[delete] auto-purge` and `[reconcile] mode` to `notify` (keeping `background` as parsed alias for opt-in `on-write`) + add explicit `brot maintain`. |
| `Q6.B` (`7A`) | Delete growing SHA-256 history arrays and hand-rolled SHA-256; extract `crates/setup`; add `brot skill install --print`; keep both native plugins (preferred) and direct `brot skill install|uninstall` via per-entry receipts in `$XDG_STATE_HOME/brot/` + `sha2` crate (restricted in `deny.toml` to `["bitrot-sanitation-setup", "bitrot-sanitation"]` so `crates/setup` uses `sha2` for receipts and the root facade uses `sha2` for `DigestPort` / `FsAtPort::file_digest`, keeping `crates/core` strictly `sha2`-free), with frozen one-time legacy receipt bootstrap. |
| `Q7.A` | Include `#1`, `#3`, `#4` (re-scoped around PR #86's `brot status`), `#5`, `#6`, `#8`, `#9`, `#12`; keep `P35` and `P37` separate `[?]` ideas in `PROJECTS.md`. |

**Explicit Non-Goals ("The Otto Lesson" — out of threat model):**
- No `brotd` resident daemon or IPC server.
- No external WASM / IPC `ObjectType` runtime in Phase 1 (gated to Phase 2).
- No Vault-style auto-expiring TTL deletion leases or `$REX_SESSION` lifecycle coupling.
- No automatic cloud deletion, no TOML/CUE rewrite of built-in rules, no multi-machine DB sync, and no TUI.
- No protection against a hostile process running under the same OS UID outside `brot`'s existing threat model (`docs/design.md` §9.0).
