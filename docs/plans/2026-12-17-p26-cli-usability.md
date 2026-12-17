# P26 CLI Usability Fixes (brot v0.10.0 + plugin v0.3.0) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix the nine usability findings from the 2026-12-17 hands-on review of the `brot` CLI, and ship the companion plugin (`smorinlabs/bitrot-sanitation-skill`) in step so agents read the new output correctly.

**Architecture:** Part A changes `brot` in place: error rendering in `crates/cli`, clean gating and the gone-target path in `crates/core/src/service/clean*`, registration presence, label wording, plan rendering, and `doctor` output. It adds one capability string, `clean-already-gone`, so the plugin can detect the only behavior that changes for scripted callers. Part B updates the plugin's skill text and widens its supported `brot` range. Part C sets the release order so neither side ships ahead of the other.

**Tech Stack:** Rust 1.96 (clap 4, serde, rusqlite), `just`, `cargo-nextest`; plugin repo: Markdown skill, TOML manifests, Python/Node hook tests (`uv`, `just`).

**Spec:** the review findings at `/private/tmp/claude-501/s/584069485412/scratchpad/brot-usability-review.md` (copied below as "Findings"), `docs/design.md` (§9 clean pipeline, §3.4 trust), and `CONFORMANCE.md`.

## Findings (spec, verbatim numbering)

| # | Finding | Evidence |
|---|---|---|
| F1 | Usage errors drop clap's suggestion, valid values, and subcommand help path | `usage_error`, `crates/cli/src/lib.rs:551`, keeps line 1 only; hint always `run 'brot --help'` |
| F2 | Clean gates are revealed one at a time | `pipeline.rs:212-241` returns on the first of: blocker, needs-validation, keep |
| F3 | A vanished target says "run the clean again", and the rerun fails with `BROT503` exit 5 | `clean_fresh.rs:272,281` |
| F4 | Registering a path that does not exist succeeds silently as `active` | `deny.rs:check_registration_type` accepts it by design (`docs/design.md:1108`) |
| F5 | `auto-detected; verify before cleanup` labels manual unattributed registrations; the list sits unheaded under `blocker list` | `scope.rs:36,200`; `render.rs:406` |
| F6 | Plans print internals: `effect: Quarantine root=…`, `<n>` and UUID paths, one path 3x | `plan_view.rs:373-397` |
| F7 | `BROT402` hint for unattributed callers omits the scripted route `--session` | `service.rs:547`, `cloud.rs:284`, `db.rs:221` |
| F8 | On a fresh machine `brot doctor` (the README's verify step) prints one line and hides the hook report | `doctor.rs:161` path returns before hooks |
| F9 | `brot doctor --fix` creates the database and still ends with `no changes` | `doctor.rs:271` counts status changes only |

## Decisions per finding

Each row: options considered, consequence, and the recommendation this plan implements. Owner confirms or overrides before Task 1 starts.

| # | Option A | Option B | Option C | Recommended |
|---|---|---|---|---|
| F1 | Print clap's full multi-line render as the message. Breaks the one-line `{code,message,hint}` envelope under `-o json` | **Lift clap's context (suggestion, valid values, usage path) into one-line message + hint.** Envelope unchanged | Add aliases (`show`→`view`). Grows the command surface; still no general fix | **B** |
| F2 | **Combine every stage-3 gate into one `BROT503` message.** Single-reason text unchanged; exit codes unchanged | Dry run continues past stage 3 and renders gates as plan refusals. Changes single-object output and JSON on stdout (R7.8 row) | Render single-object refusals as report rows like batches. Same R7.8 cost, does not fix serial discovery | **A** |
| F3 | **First clean of a vanished target records `gone` and succeeds with outcome `already-gone`, exit 0. A later clean of a `gone` object stays `BROT503` (consistent with cleaned, CONFORMANCE R6.1) with an honest message** | Both runs exit 0 (rm -f semantics). Changes the documented R6.1 row for `cleaned` too | Keep the error, fix only the text. Agents still see a failure for a reached goal | **A** |
| F4 | **Stderr note at explicit registration when a `file`/`directory` path is absent; JSON gains `missing_on_disk: true`.** Register-before-create stays legal | Refuse unless `--allow-missing`. Breaks register-before-create (design §1108) and the skill's flow | Record `gone` immediately. Wrong for register-before-create | **A** |
| F5 | **Heading `needs validation (N):` + label chosen by trust: hook keeps today's text, unattributed gets `registered outside any session; verify before cleanup`** | Move the list out of `blocker list` entirely. Loses the reminder agents rely on | Neutral text for all. Changes agent hook context (`fyi.rs`) | **A** |
| F6 | Human sentence per effect type. Many effect types to word | **Drop `effect:` lines and shorten `capture:` unless `-v`; replace `<n>` with `next` in verbose.** JSON unchanged | Leave as is | **B** |
| F7 | **Add the route to the hint: `run it from an agent session or a terminal, or pass --session <harness>:<id> (or set BROT_SESSION)`.** Verified: `--session claude-code:abc123` creates the session and `validate` succeeds | Add a `--as-human` flag. Weakens the D-14 trust rule | — | **A** |
| F8 | `doctor` creates the DB. Violates "doctor is report-only" | **Show the missing-DB line, then the hook and attribution report as on a live machine; reword: `no database at … yet: brot creates it on first use, or run 'brot doctor --fix'`** | — | **B** |
| F9 | **Count creation/migration as a change; final line names it, e.g. `created the database (schema v7)`** | Print a summary first. Reorders an established output | — | **A** |
| Plugin range | Raise floor to `>=0.10.0, <0.11.0`. Forces every user to upgrade `brot` | **Widen to `>=0.9.0, <0.11.0`; skill branches on capability `clean-already-gone`** | — | **B** |

## Global Constraints

- Rust `rust-version = "1.96"`; zero `unsafe`; no `tokio` (`just no-tokio`).
- `just all` passes in each task's final step; `make check` passes before Task 1.
- Error envelope stays `{"error":{"code","message","hint"}}`, one line, on stderr (CONFORMANCE R7.8).
- Exit codes stay as CONFORMANCE R6.1 records, except the one change F3 makes (`already-gone` exits 0).
- `brot hook …` still exits 0 and writes nothing to stderr: no task adds output on the hook path.
- `fyi.rs` hook context text stays byte-identical (agents parse it).
- Workspace version `0.9.0` → `0.10.0`; plugin `0.2.0` → `0.3.0`.
- Every commit message follows Conventional Commits and ends with the session attribution line.
- Work happens in worktrees from `origin/main`: `../bitrot-sanitation-p26` (brot), `../bitrot-sanitation-skill-p26` (plugin).

## Review Focus

1. A usage error with global flags before the subcommand (`brot -o json object regster x`) still derives the hint `run 'brot object --help'` and prints one JSON line. Test in Task 1.
2. A batch with one vanished target and one cleanable target exits 0, and both rows print. Test in Task 3.
3. `brot -q object register --type file <missing>` prints nothing on stderr; `-o json` keeps stdout pure JSON with the note on stderr. Test in Task 4.
4. A hook-registered object still shows exactly `auto-detected; verify before cleanup`. Test in Task 5.
5. The confirm prompt (`pipeline.rs:413`) uses the short plan form, so a TTY prompt shrinks too. Test in Task 6.

---

## Part A — brot (P26, v0.10.0)

### Task 0: Set up and track

- [ ] Create worktree: `git -C ~/c/bitrot-sanitation worktree add ../bitrot-sanitation-p26 -b feat/p26-cli-usability origin/main`
- [ ] Run `make check` in it. Expected: all dependencies OK.
- [ ] Add `## [~] Project P26: CLI usability fixes (v0.10.0)` to `PROJECTS.md` with tasks `P26-T01`…`P26-T10` mirroring Tasks 1–10 below and the Deliverable from Task 10.
- [ ] Commit: `docs(projects): add P26 CLI usability fixes`

### Task 1: Usage errors keep clap's guidance (F1)

**Files:**
- Modify: `crates/cli/src/lib.rs:551-566` (`usage_error`)
- Test: `crates/cli/src/tests_support.rs` (beside `failures_map_to_codes`)

**Interfaces:**
- Produces: `fn help_path(e: &clap::Error) -> String` — `"brot object update"`; `"brot"` when no subcommand matched. Derived from `ContextKind::Usage`: the words after `Usage:` up to the first word starting with `[` or `<`.
- `usage_error(e: &clap::Error) -> BrotError` keeps its signature.

- [ ] **Step 1: Write failing tests** `usage_errors_carry_suggestion_values_and_path`, using `h.run_with` and matching `CliError::Failure { error, .. }`:
  - `["brot","object","regster","x"]` → message `unrecognized subcommand 'regster'; did you mean 'register'?`, hint `run 'brot object --help'`
  - `["brot","object","update","obj_1","--status","bogus"]` → message starts `invalid value 'bogus' for '--status <STATUS>'; possible values: ` and contains `active`, hint `run 'brot object update --help'`
  - `["brot","-o","json","object","regster","x"]` → same hint (Review Focus 1)
  - `["brot","frob"]` → hint `run 'brot --help'`
- [ ] **Step 2:** `cargo nextest run -p bitrot-sanitation-cli usage_errors_carry` → FAIL (hint is `run 'brot --help'`).
- [ ] **Step 3:** In `usage_error`, append `; did you mean '{s}'?` from `ContextKind::SuggestedSubcommand` / `SuggestedArg`, append `; possible values: {a, b, …}` from `ContextKind::ValidValue`, and set the hint to `run '{help_path} --help'`. Keep the existing `MissingRequiredArgument` handling.
- [ ] **Step 4:** Re-run → PASS. Run `cargo nextest run -p bitrot-sanitation-cli` → no other failures.
- [ ] **Step 5:** Commit `fix(cli): keep clap suggestions, valid values, and subcommand help path in usage errors`

### Task 2: One refusal names every clean gate (F2)

**Files:**
- Modify: `crates/core/src/service/clean/pipeline.rs:212-241` (stage 3)
- Test: `crates/core/src/service/clean/tests.rs`

**Interfaces:**
- Produces: `fn gate_refusal(id: ObjectId, fresh: &Fresh) -> Option<BrotError>` in `pipeline.rs`; returns `BROT503` (`not_cleanable`).
- Message rule: the first applicable gate's current text, exactly as today (blocker text including its `not evaluated` suffix, or `{id} is pinned keep`), then `; it also needs validation: run 'brot object validate {id}'` when `fresh.needs_validation` is also true. A lone needs-validation gate keeps today's text `{id} needs validation; run 'brot object validate {id}' first`.

- [ ] **Step 1: Write failing test** `stage3_names_blocker_and_validation_together`: an unattributed-registered object with an open agent blocker; `object_clean(dry_run: true)` error message ==
  `obj_1 has an unresolved blocker; resolve it or wait for it; it also needs validation: run 'brot object validate obj_1'`, code `BROT503`.
- [ ] **Step 2:** Run → FAIL (second clause missing).
- [ ] **Step 3:** Implement `gate_refusal`; stage 3 becomes `if let Some(e) = gate_refusal(id, &fresh) { return Err(e); }`.
- [ ] **Step 4:** `cargo nextest run -p bitrot-sanitation-core clean` → PASS, existing single-gate assertions unchanged.
- [ ] **Step 5:** Commit `fix(clean): name every stage-3 gate in one refusal`

### Task 3: A vanished target ends as `already-gone` (F3)

**Files:**
- Modify: `crates/core/src/service/clean_fresh.rs:255-282`, `crates/core/src/service/clean/pipeline.rs` (stage 3), `crates/core/src/service/clean.rs` (`CleanResult`), the gone-object refusal text in `pipeline.rs`
- Modify: `crates/cli/src/lib.rs:41` capability list
- Test: `crates/core/src/service/clean/tests.rs`, `tests/cli/main.rs:119` area

**Interfaces:**
- Produces: `CleanResult::already_gone(id: ObjectId, effective_policy: CleanPolicy, dry_run: bool) -> CleanResult` with `outcome = "already-gone"`, `risk_class` `low`, no error, message `"{id} was already gone (found missing); recorded as gone, nothing to clean"` (dry run: `"{id} is gone (found missing); a clean would record it as gone"`).
- `fresh_status` no longer returns `Err(stale(..))` when the corrected status is `Gone`: it writes the correction (not in dry run) and returns `Ok(Fresh { status: Gone, .. })`. All other stale corrections keep `"…; corrected, run the clean again"`.
- Capability string `"clean-already-gone"` added to the list at `crates/cli/src/lib.rs:41`.
- Refusal for an object already stored `gone` stays `BROT503`, message `{id} is already gone; nothing to clean`.

- [ ] **Step 1: Write failing tests**
  - `vanished_target_is_already_gone_and_succeeds`: register a file, delete it on the fake fs, `clean --yes` → outcome `already-gone`, `report.exit_error() == None`, stored status `gone`.
  - `batch_with_vanished_and_cleanable_exits_zero` (Review Focus 2): two objects → outcomes `["already-gone","quarantined"]`, `exit_error() == None`.
  - `second_clean_of_gone_is_503_with_plain_text`: message `obj_1 is already gone; nothing to clean`.
  - in `tests/cli/main.rs`: `caps.contains(&"clean-already-gone")`.
- [ ] **Step 2:** Run → FAIL.
- [ ] **Step 3:** Implement per Interfaces; keep the `gone_still` re-read under lock before accepting `Gone`.
- [ ] **Step 4:** `cargo nextest run` → PASS; update any test asserting `corrected, run the clean again` for a gone correction.
- [ ] **Step 5:** Commit `feat(clean): report a vanished target as already-gone and exit 0`

### Task 4: Note an absent path at registration (F4)

**Files:**
- Modify: `crates/core/src/clean/deny.rs:310-345`, `crates/core/src/service.rs:834-840` (`prepare`), `Registered` at `crates/core/src/service.rs:376`, `crates/cli/src` register rendering
- Test: `crates/cli/src/tests_support.rs`

**Interfaces:**
- `check_registration_type(loc, ports) -> Result<OnDisk, BrotError>` with `pub enum OnDisk { Present, Missing, NotAPath }`.
- `Registered` gains `#[serde(skip_serializing_if = "std::ops::Not::not")] pub missing_on_disk: bool`.
- CLI `object register` (not `brot hook`) writes to stderr, unless `-q`: `note: {path} does not exist yet; brot tracks it as active until a clean finds it missing`.

- [ ] **Step 1: Write failing tests** `register_notes_a_missing_path`: table stderr contains the note; `-q` stderr empty; `-o json` stdout parses and has `"missing_on_disk": true`; an existing path has no field and no note (Review Focus 3).
- [ ] **Step 2:** Run → FAIL. **Step 3:** Implement. **Step 4:** Run → PASS; `cargo nextest run` green.
- [ ] **Step 5:** Commit `feat(register): note when a file or directory path does not exist yet`

### Task 5: Validation list gets a heading and an honest label (F5)

**Files:**
- Modify: `crates/core/src/service/scope.rs:36,200`, `crates/cli/src/render.rs:406` (table arm of `Rendered::WithValidation`)
- Test: `crates/cli/src/tests_support.rs:985-1000` (existing label assertions)

**Interfaces:**
- New `pub const UNATTRIBUTED_LABEL: &str = "registered outside any session; verify before cleanup";`
- `ValidationItem.label` = `VALIDATION_LABEL` when the object's trust is `hook`, `UNATTRIBUTED_LABEL` when `unattributed`.
- Table render prints `needs validation ({n}):` before the items, items indented two spaces. JSON shape unchanged.
- `fyi.rs` untouched.

- [ ] **Step 1: Write failing tests** `validation_section_has_heading_and_trust_label`: an unattributed registration under `blocker list` → output contains `needs validation (1):` and `registered outside any session`; a hook registration → label `auto-detected; verify before cleanup` (Review Focus 4).
- [ ] **Step 2:** FAIL. **Step 3:** Implement. **Step 4:** PASS; update the snapshot at `tests_support.rs:990`.
- [ ] **Step 5:** Commit `fix(render): head the needs-validation list and label it by trust`

### Task 6: Short plan form by default (F6)

**Files:**
- Modify: `crates/core/src/clean/plan_view.rs:350` (`lines`), callers `crates/cli/src/clean.rs:93`, `crates/core/src/service/clean.rs:388`, `crates/core/src/service/clean/pipeline.rs:413`
- Test: `crates/core/src/clean/plan_view.rs` tests, `tests/clean_dry_run.rs`

**Interfaces:**
- `pub fn lines(p: &PlanView, detail: Detail) -> Vec<String>`; `pub enum Detail { Short, Full }`.
- `Short`: omit `effect:` lines; `capture:` becomes `  capture: {file_name(src)} -> {area} quarantine` (area = `central` or `beside the item`). `Full`: today's lines, with `<n>` printed as `next`.
- CLI passes `Full` when the global `--verbose` count > 0. The confirm prompt (`pipeline.rs:413`) and `service/clean.rs:388` use `Short`.

- [ ] **Step 1: Write failing tests** `short_plan_hides_effect_and_shortens_capture` (no line starts with `  effect:`; capture line equals `  capture: scratch.txt -> central quarantine`); `full_plan_prints_next_not_placeholder`; prompt text test asserts no `effect:` (Review Focus 5).
- [ ] **Step 2:** FAIL. **Step 3:** Implement. **Step 4:** PASS; update snapshots under `crates/cli/src/snapshots`.
- [ ] **Step 5:** Commit `feat(clean): print a short plan by default; full detail with -v`

### Task 7: Unattributed hint names `--session` (F7)

**Files:** `crates/core/src/service.rs:547`, `crates/core/src/service/cloud.rs:284`, `crates/core/src/service/db.rs:221`; test in `crates/core/src/service` tests.

- [ ] **Step 1:** Failing test `unattributed_hint_names_session_route`: hint == `run it from an agent session or a terminal, or pass --session <harness>:<id> (or set BROT_SESSION)`.
- [ ] **Step 2:** FAIL. **Step 3:** One shared `const UNATTRIBUTED_HINT: &str` used at all three sites. **Step 4:** PASS.
- [ ] **Step 5:** Commit `fix(errors): name the --session route in the unattributed hint`

### Task 8: Fresh-machine `doctor` shows the hook report (F8)

**Files:** `crates/cli/src/doctor.rs:150-170` and the missing-DB early return in `crates/core/src/service/doctor.rs`; test `crates/cli/src/tests_support.rs:1412`.

- [ ] **Step 1:** Failing test `doctor_without_database_still_reports_hooks`: no DB → first line `no database at {path} yet: brot creates it on first use, or run 'brot doctor --fix'`; output also contains `hooks per harness`; DB file still absent afterwards (report-only).
- [ ] **Step 2:** FAIL. **Step 3:** Run the hook and attribution checks with no store (hook events read as none). **Step 4:** PASS.
- [ ] **Step 5:** Commit `fix(doctor): report hooks on a machine with no database yet`

### Task 9: `doctor --fix` names what it created (F9)

**Files:** `crates/cli/src/doctor.rs:270-280`, `DoctorReport` change count in `crates/core/src/service/doctor.rs`.

- [ ] **Step 1:** Failing test `doctor_fix_reports_database_creation`: fresh `--fix` → last line `created the database (schema v{latest})`; a second `--fix` → `no changes`; a migration → `migrated the database (v{found} → v{latest})`.
- [ ] **Step 2:** FAIL. **Step 3:** Count `SchemaState::Missing`/`Migrated` under `--fix` and render the line. **Step 4:** PASS.
- [ ] **Step 5:** Commit `fix(doctor): say when --fix created or migrated the database`

### Task 10: Docs, conformance, version (brot)

- [ ] `README.md`: refresh the "See It Work" dry-run and clean examples to the short plan form; Verify step text matches Task 8.
- [ ] `CONFORMANCE.md`: update R6.1 row (already-gone exits 0; clean of a stored `gone` stays `BROT503`), add a dated log row for v0.10.0.
- [ ] `docs/design.md` §9 stage 3 (combined gate text) and the F3 gone path; §1108 note about the registration note.
- [ ] Bump workspace version to `0.10.0`; `just all` and `just test-slow` green.
- [ ] Flip P26 tasks to `[x]`; Deliverable:
  ```sh
  brot object regster x            # error … did you mean 'register'? / hint: run 'brot object --help'
  brot object clean <vanished-id>  # obj_N already-gone … exit 0
  brot --version -o json           # capabilities include "clean-already-gone"
  ```
- [ ] Commit `docs: P26 usability docs, conformance, and v0.10.0`; push; open PR. **Do not tag yet** (Part C).

---

## Part B — companion plugin (`bitrot-sanitation-skill` v0.3.0)

### Task 11: Skill text and supported range

**Files** (all under `plugins/brot/` in a worktree `../bitrot-sanitation-skill-p26` on `feat/brot-0.10-usability` from `origin/main`):
- `compat.toml`: `brot = ">=0.9.0, <0.11.0"`; comment names `clean-already-gone`.
- `skills/brot/references/cleanup.md`:
  - Refusals table, `BROT503` row: one refusal now lists every gate (blocker and validation together); "already cleaned" → "already cleaned or already gone".
  - New row or sentence: outcome `already-gone` (exit 0) means the target vanished before the clean; report it as gone, nothing to restore. Only when `brot --version -o json` lists `clean-already-gone`; older `brot` reports `BROT502 … corrected, run the clean again` for the same case.
  - Sequence step 1: table output is the short plan; ask for `-v` or `-o json` for full effect detail.
- `skills/brot/references/registration.md`: the `note: … does not exist yet` line on registering before creating is expected and harmless; unattributed objects are labelled `registered outside any session`; the scripted route is `--session <harness>:<id>`.
- `skills/brot/references/degraded-modes.md`: add `clean-already-gone` to the capability list and the pre-0.10 fallback.
- `RELEASE-NOTES.md`: `## v0.3.0` entry; `plugin.meta.toml` and `harness.toml` version `0.3.0`.

- [ ] **Step 1:** Add a test in `tests/` (follow the existing compat test, if any, else a `pytest` in `tests/hooks.py`'s style) asserting `compat.toml` accepts `0.9.0` and `0.10.0` and rejects `0.11.0`.
- [ ] **Step 2:** Run the plugin's `just` test recipe → FAIL. **Step 3:** Make the edits above. **Step 4:** Tests PASS; run `skill-quality` against the worktree path (not the installed placement).
- [ ] **Step 5:** Commit `feat(brot): support brot 0.10 usability changes`; push; open PR.

---

## Part C — release order

Brot's plugin range check means order matters: a `brot` 0.10.0 release before plugin 0.3.0 makes the installed skill report `brot` as unsupported.

1. Merge both PRs (merge commits). Neither is tagged yet.
2. Release plugin v0.3.0 first (`skill-harness-release`): its range already accepts the current 0.9.0, so nothing breaks.
3. Tag and release `brot` v0.10.0.
4. `git pull --ff-only` in both main checkouts; reinstall/update the plugin per harness; run `skill-system-doctor` and `brot doctor` to confirm the live placement reads 0.3.0 and accepts 0.10.0.
5. Remove both worktrees, `git worktree prune`, `git branch -d` both branches.
