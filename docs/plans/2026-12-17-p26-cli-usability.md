# P26 CLI Usability Fixes (brot v0.10.0 + plugin v0.3.0) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix the nine usability findings from the 2026-12-17 hands-on review of the `brot` CLI, and ship the companion plugin (`smorinlabs/bitrot-sanitation-skill`) in step so agents read the new output correctly.

**Architecture:** Part A changes `brot` in place: error rendering in `crates/cli`, clean gating and the gone-target path in `crates/core/src/service/clean*`, registration presence, label wording, plan rendering, and `doctor` output. It adds one capability string, `clean-already-gone`, so the plugin can detect the only behavior that changes for scripted callers. Part B updates the plugin's skill text and widens its supported `brot` range. Part C sets the release order so neither side ships ahead of the other.

**Tech Stack:** Rust 1.96 (clap 4, serde, rusqlite), `just`, `cargo-nextest`; plugin repo: Markdown skill, TOML manifests, Python/Node hook tests (`uv`, `just`).

**Spec:** `docs/reviews/2026-12-17-cli-usability-review.md` (summarized below as "Findings"), `docs/design.md` (§9 clean pipeline, §3.4 trust, P09-T10 gone cloud objects), and `CONFORMANCE.md`.

**Base:** the review ran on branch `docs/readme-and-setup-guide` @ `b5cc8a7`. Its `crates/` and `src/` are identical to `origin/main` @ `2ab2df1`, so every code line number here holds on `origin/main`. Its `README.md` overhaul and `docs/setup.md` are not merged yet: Task 10's README step waits for that branch.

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
| F9 | `brot doctor --fix` on a fresh machine prints `schema migrated (v0 → v7)` first, then ends with `no changes` | `doctor.rs:163` words creation as a migration; `doctor.rs:271` counts status changes only |
| F10 (plugin) | The skill never mentions `BROT502` (stale status corrected), so agents have no rule for it | `grep BROT502 plugins/brot/skills` in the plugin repo finds nothing |

## Decisions per finding

Each row: options considered, consequence, and the recommendation this plan implements. Owner confirms or overrides before Task 1 starts.

| # | Option A | Option B | Option C | Recommended |
|---|---|---|---|---|
| F1 | Print clap's full multi-line render as the message. Breaks the one-line `{code,message,hint}` envelope under `-o json` | **Lift clap's context (suggestion, valid values, usage path) into one-line message + hint.** Envelope unchanged | Add aliases (`show`→`view`). Grows the command surface; still no general fix | **B** |
| F2 | **Combine every stage-3 gate into one `BROT503` message.** Single-reason text unchanged; exit codes unchanged | Dry run continues past stage 3 and renders gates as plan refusals. Changes single-object output and JSON on stdout (R7.8 row) | Render single-object refusals as report rows like batches. Same R7.8 cost, does not fix serial discovery | **A** |
| F3 | **For `file` and `directory` only: the first clean of a vanished target records `gone` and succeeds with outcome `already-gone`, exit 0. A later clean of a stored `gone` file/directory stays `BROT503` (consistent with cleaned, CONFORMANCE R6.1) with an honest message. Worktrees (git may still list a stale entry, which clean prunes) and cloud objects (P09-T10 `mark-cleaned` hint) keep today's paths** | Both runs exit 0 (rm -f semantics). Changes the documented R6.1 row for `cleaned` too | Keep the error, fix only the text. Agents still see a failure for a reached goal | **A** |
| F4 | **Stderr note at explicit registration when a `file`/`directory` path is absent; JSON gains `missing_on_disk: true`.** Register-before-create stays legal | Refuse unless `--allow-missing`. Breaks register-before-create (design §1108) and the skill's flow | Record `gone` immediately. Wrong for register-before-create | **A** |
| F5 | **Heading `needs validation (N):` + label chosen by trust: `hook` keeps today's text; `null` (imported) gets `imported; verify before cleanup`; every other trust (`unattributed`, and `agent`/`human` objects flagged by an unattributed revival) gets `registered outside any session; verify before cleanup`** | Move the list out of `blocker list` entirely. Loses the reminder agents rely on | Neutral text for all. Changes agent hook context (`fyi.rs`) | **A** |
| F6 | **Word each effect in plain language (`effect: move to quarantine`); unknown effect names fall back to today's generic text; print `<n>` as `next`.** Nothing hidden; JSON unchanged | Hide `effect:`/`capture:` unless `-v`. Rejected: `effect:` is the only description of some actions (`GitBackupRefs`, `GitWorktreeArchive`), and `-v` is documented as stderr diagnostics, so it must not change stdout | Leave as is | **A** |
| F7 | **Hint names a real session: `run it from an agent session or a terminal, or pass --session <id> of a live session (see 'brot session list')`.** Consequence checked: an invented `--session claude-code:abc123` silently creates `ses_1` as an active session (later presumed dead), so the hint must not invite invented IDs | Hint shows `--session <harness>:<id>` with any id. Litters the session table | Add a `--as-human` flag. Weakens the D-14 trust rule | **A** |
| F8 | `doctor` creates the DB. Violates "doctor is report-only" | **Show the missing-DB line, then the hook and attribution report as on a live machine; reword: `no database at … yet: brot creates it on first use, or run 'brot doctor --fix'`** | — | **B** |
| F9 | **Wording only: a v0 start prints `created the database (schema v7)` instead of `schema migrated (v0 → v7)`, and the final line no longer says `no changes` after a creation or migration** | Leave as is: the first line already tells the truth | — | **A** |
| F10 | **Add a `BROT502` row to the skill's Refusals table: the stored status was corrected; rerun the clean once; if it repeats, report it** | Leave it out | — | **A** |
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
5. A vanished file that also needs validation (or has an open blocker) ends `already-gone`, not `BROT503`: the gone check runs before the stage-3 gates. Test in Task 3.

---

## Part A — brot (P26, v0.10.0)

### Task 0: Set up and track

- [ ] Merge the plan PR (`docs/p26-cli-usability-plan`, holding this file and the review) first, then `git -C ~/c/bitrot-sanitation fetch origin`.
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
- Modify: `crates/core/src/service/clean_fresh.rs:255-282`, `crates/core/src/service/clean/pipeline.rs` (stage 3 and the `Status::Gone` arms), `crates/core/src/service/clean.rs` (`CleanResult`), `crates/cli/src/clean.rs:86-91` (`table`)
- Modify: `crates/cli/src/lib.rs:41` capability list
- Test: `crates/core/src/service/clean/tests.rs`, `tests/cli/main.rs:119` area

**Interfaces:**
- Produces: `CleanResult::already_gone(id: ObjectId, effective_policy: CleanPolicy, dry_run: bool) -> CleanResult` with `outcome = "already-gone"`, `risk_class` `low`, no error, message `"{id} was already gone (found missing); recorded as gone, nothing to clean"` (dry run: `"{id} is gone (found missing); a clean would record it as gone"`).
- Scope: object types `file` and `directory` only. For every other type the stale-`gone` correction keeps today's `"…; corrected, run the clean again"`.
- `fresh_status` no longer returns `Err(stale(..))` when a `file`/`directory` correction lands on `Gone`: it writes the correction (not in dry run) and returns `Ok(Fresh { status: Gone, .. })`. Stage 3 checks `fresh.status == Status::Gone` **before** `gate_refusal` (Task 2) and returns `CleanResult::already_gone`.
- Capability string `"clean-already-gone"` added to the list at `crates/cli/src/lib.rs:41`.
- The generic `Status::Gone` refusal arm in `pipeline.rs` (after the worktree and cloud arms at `:360-382`, which stay as they are) uses message `{id} is already gone; nothing to clean`, still `BROT503`.
- Rendering: `table` in `crates/cli/src/clean.rs:86-91` prints a row's `message` when there is no code too: `obj_3 already-gone: obj_3 was already gone (found missing); recorded as gone, nothing to clean`, then `  policy:` / `  risk:`. JSON: the result object with `"outcome":"already-gone"` and `"message"`. `-o name`: the ID, as for other successes.

- [ ] **Step 1: Write failing tests**
  - `vanished_target_is_already_gone_and_succeeds`: register a file, delete it on the fake fs, `clean --yes` → outcome `already-gone`, `report.exit_error() == None`, stored status `gone`.
  - `vanished_target_beats_gates` (Review Focus 5): a vanished unattributed file with an open blocker → outcome `already-gone`, no error.
  - `batch_with_vanished_and_cleanable_exits_zero` (Review Focus 2): two objects → outcomes `["already-gone","quarantined"]`, `exit_error() == None`.
  - `second_clean_of_gone_is_503_with_plain_text`: message `obj_1 is already gone; nothing to clean`.
  - `vanished_worktree_keeps_rerun_path`: a worktree whose directory vanished → today's `BROT502 … corrected, run the clean again`.
  - `gone_cloud_keeps_mark_cleaned_hint`: unchanged hint text from `pipeline.rs:378`.
  - in `crates/cli/src/tests_support.rs`: table row text above; in `tests/cli/main.rs`: `caps.contains(&"clean-already-gone")`.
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
- New `pub const UNATTRIBUTED_LABEL: &str = "registered outside any session; verify before cleanup";` and `pub const IMPORTED_LABEL: &str = "imported; verify before cleanup";`
- `ValidationItem.label` by the object's trust: `hook` → `VALIDATION_LABEL`; `null` (imported) → `IMPORTED_LABEL`; any other → `UNATTRIBUTED_LABEL`.
- Table render prints `needs validation ({n}):` before the items, items indented two spaces. JSON shape unchanged.
- `fyi.rs` untouched.

- [ ] **Step 1: Write failing tests** `validation_section_has_heading_and_trust_label`: an unattributed registration under `blocker list` → output contains `needs validation (1):` and `registered outside any session`; a hook registration → label `auto-detected; verify before cleanup` (Review Focus 4); an object from `db import` with no local registration → `imported; verify before cleanup`.
- [ ] **Step 2:** FAIL. **Step 3:** Implement. **Step 4:** PASS; update the snapshot at `tests_support.rs:990`.
- [ ] **Step 5:** Commit `fix(render): head the needs-validation list and label it by trust`

### Task 6: Plain-language effect lines (F6)

**Files:**
- Modify: `crates/core/src/clean/plan_view.rs:373-397` (generic effect fallback) and the `capture:` line at `plan_view.rs` (`"  capture: {} -> {} ({})"`)
- Test: `crates/core/src/clean/plan_view.rs` tests, `tests/clean_dry_run.rs`

**Interfaces:**
- Produces: `fn effect_phrase(name: &str) -> Option<&'static str>` in `plan_view.rs`, one phrase per `Effect` variant (`crates/core/src/clean/model.rs:348`):

  | Variant | Phrase |
  |---|---|
  | `Quarantine` | `move to quarantine` |
  | `Unlink` | `delete permanently (no quarantine)` |
  | `Trash` | `move to the macOS Trash` |
  | `GitBackupRefs` | `pin backup refs under refs/brot/backup/` |
  | `GitWorktreeArchive` | `archive the worktree (HEAD backup ref, patches, untracked files)` |
  | `GitWorktreeRemove` | `remove the worktree` |
  | `GitBranchDeleteLocal` | `delete the local branch` |
  | `GhPrClose` | `close the pull request (its head branch is kept)` |
  | `MarkOnly` | `record as cleaned; nothing on disk changes` |
  | `PrintCommand` | unchanged (already rendered as `run:` / `set by:` / `then:`) |

- Line format: `  effect: {phrase}`, then ` ({k}={v}, …)` for every key except `effect`, `root` and `path` (the `path:` line already shows those). A name `effect_phrase` does not know keeps today's generic `{name} k=v` line.
- The dry-run `<n>` slot in `capture:` prints as `next`. JSON is unchanged (it carries the raw effects); the `proceed? [y/N]` prompt uses these lines, so it reads the same way.

- [ ] **Step 1: Write failing tests** `quarantine_effect_reads_in_plain_language` (line == `  effect: move to quarantine`); `every_effect_variant_has_a_phrase` (each variant name above returns `Some`, except `PrintCommand`); `unknown_effect_keeps_generic_line`; `dry_run_capture_prints_next_not_placeholder`.
- [ ] **Step 2:** FAIL. **Step 3:** Implement. **Step 4:** PASS; update dry-run assertions in `tests/clean_dry_run.rs` that match `effect:` text.
- [ ] **Step 5:** Commit `feat(clean): word plan effects in plain language`

### Task 7: Unattributed hint names a live session (F7)

**Files:** `crates/core/src/service.rs:547`, `crates/core/src/service/cloud.rs:284`, `crates/core/src/service/db.rs:221`; test in the `crates/core/src/service` tests.

- [ ] **Step 1:** Failing test `unattributed_hint_names_session_route`: hint == `run it from an agent session or a terminal, or pass --session <id> of a live session (see 'brot session list')`.
- [ ] **Step 2:** FAIL. **Step 3:** One shared `const UNATTRIBUTED_HINT: &str` used at all three sites. **Step 4:** PASS.
- [ ] **Step 5:** Commit `fix(errors): name the live-session route in the unattributed hint`

### Task 8: Fresh-machine `doctor` shows the hook report (F8)

**Files:** `crates/cli/src/doctor.rs:150-170` and the missing-DB early return in `crates/core/src/service/doctor.rs`; test `crates/cli/src/tests_support.rs:1412`.

- [ ] **Step 1:** Failing test `doctor_without_database_still_reports_hooks`: no DB → first line `no database at {path} yet: brot creates it on first use, or run 'brot doctor --fix'`; output also contains `hooks per harness`; DB file still absent afterwards (report-only).
- [ ] **Step 2:** FAIL. **Step 3:** Run the hook and attribution checks with no store (hook events read as none). **Step 4:** PASS.
- [ ] **Step 5:** Commit `fix(doctor): report hooks on a machine with no database yet`

### Task 9: `doctor --fix` words a creation as a creation (F9)

**Files:** `crates/cli/src/doctor.rs:153-167` (`schema_line`) and `:270-280`; `DoctorReport` at `crates/core/src/service/doctor.rs:317`.

- [ ] **Step 1:** Failing test `doctor_fix_words_creation`: fresh `--fix` → first line `created the database (schema v{latest})`, last line not `no changes`; a second `--fix` → last line `no changes`; a v6 database → `schema migrated (v6 → v{latest})` unchanged.
- [ ] **Step 2:** FAIL. **Step 3:** `SchemaState::Migrated` with `found == 0` renders as creation; the final line counts a creation or migration as a change (`1 change applied`). **Step 4:** PASS.
- [ ] **Step 5:** Commit `fix(doctor): say when --fix created the database`

### Task 10: Docs, conformance, version (brot)

- [ ] `README.md` (only after `docs/readme-and-setup-guide` merges; otherwise do this step on that branch): refresh the "See It Work" dry-run/clean examples to the Task 6 effect wording; Verify step text matches Task 8.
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

### Task 11: Skill text, supported range, and `BROT502` guidance

Worktree: `git -C ~/c/bitrot-sanitation-skill worktree add ../bitrot-sanitation-skill-p26 -b feat/brot-0.10-usability origin/main` (both existing skill worktrees are merged; no overlap). Version bump and `RELEASE-NOTES.md` are left to `skill-harness-release` in Part C.

**Files** (under `plugins/brot/`):
- `compat.toml`: `brot = ">=0.9.0, <0.11.0"`; the comment names `clean-already-gone`.
- `skills/brot/references/cleanup.md`, Refusals table:
  - `BROT503` row: one refusal now names every gate (blocker and validation together); "already cleaned" → "already cleaned or already gone".
  - New `BROT502` row (F10): "Stored status was stale and brot corrected it" → "Run the same clean once more; if it repeats, report it to the user".
  - New sentence under "The sequence": outcome `already-gone` (exit 0, only when `brot --version -o json` lists `clean-already-gone`) means the file or directory vanished before the clean: report it as gone, nothing to restore. Older `brot` reports the same case as `BROT502`.
- `skills/brot/references/registration.md`: the `note: … does not exist yet` line when registering before creating is expected; unattributed objects are labelled `registered outside any session`; the scripted route is `--session <id>` of a live session.
- `skills/brot/references/degraded-modes.md`: add `clean-already-gone` to the capability list with the pre-0.10 fallback.

- [ ] **Step 1:** Make the edits.
- [ ] **Step 2:** Verify: `grep -n "BROT502\|already-gone\|clean-already-gone" plugins/brot/skills/brot/references/*.md` shows each new text; `grep -n "0.11.0" plugins/brot/compat.toml` matches.
- [ ] **Step 3:** `just all` in the plugin worktree → PASS (`gen-check` keeps generated hook files in sync); run `skill-quality` against the worktree path, not the installed placement.
- [ ] **Step 4:** Commit `feat(brot): support brot 0.10 usability changes and explain BROT502`; push; open PR.

## Part C — release order

Brot's plugin range check means order matters: a `brot` 0.10.0 release before plugin 0.3.0 makes the installed skill report `brot` as unsupported.

1. Merge both PRs (merge commits). Neither is tagged yet.
2. Release plugin v0.3.0 first with `skill-harness-release` (it bumps `plugin.meta.toml`, `harness.toml`, and `RELEASE-NOTES.md`): its range already accepts the current 0.9.0, so nothing breaks.
3. Tag and release `brot` v0.10.0.
4. `git pull --ff-only` in both main checkouts; reinstall/update the plugin per harness; run `skill-system-doctor` and `brot doctor` to confirm the live placement reads 0.3.0 and accepts 0.10.0.
5. Remove both worktrees, `git worktree prune`, `git branch -d` both branches.
