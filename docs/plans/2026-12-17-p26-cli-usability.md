# P26 CLI Usability Fixes (brot v0.10.0 + plugin v0.3.0) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix the nine usability findings from the 2026-12-17 hands-on review of the `brot` CLI, and ship the companion plugin (`smorinlabs/bitrot-sanitation-skill`) in step so agents read the new output correctly.

**Architecture:** Part A changes `brot` in place: error rendering in `crates/cli`, clean gating and the gone-target path in `crates/core/src/service/clean*`, registration presence, label wording, plan rendering, and `doctor` output. No exit code changes (the exit-0 `already-gone` idea is deferred; see the end). Part B updates the plugin's skill text and widens its supported `brot` range. Part C sets the release order so neither side ships ahead of the other.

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
| F3 | First clean of a vanished file/directory succeeds as `already-gone`, exit 0. **Deferred** (see "Deferred"): the Codex review showed it needs a new planning result type for both clean paths, live-to-gone transition checks so stale worktrees are not skipped, batch-preview simulation for parent/child IDs, and plugin outcome handling | Both runs exit 0 (rm -f semantics). Same costs plus the R6.1 `cleaned` row | **Keep codes and exits; fix the text. For `file`/`directory`, the correction message ends `recorded as gone; there is nothing left to clean` with no rerun advice, and a stored-`gone` clean says `{id} is already gone; nothing to clean`. Worktree and cloud arms unchanged** | **C** |
| F4 | **Stderr note at explicit registration when a `file`/`directory` path is absent; JSON gains `missing_on_disk: true`.** Register-before-create stays legal | Refuse unless `--allow-missing`. Breaks register-before-create (design §1108) and the skill's flow | Record `gone` immediately. Wrong for register-before-create | **A** |
| F5 | **Heading `needs validation (N):` + label chosen by the source of the newest `hook` or `unattributed` registration (the one that set the flag; trust is a historical maximum, so it cannot decide): `hook` keeps today's text; `unattributed` gets `registered outside any session; verify before cleanup`; no such registration (imported) gets `imported; verify before cleanup`** | Move the list out of `blocker list` entirely. Loses the reminder agents rely on | Neutral text for all. Changes agent hook context (`fyi.rs`) | **A** |
| F6 | **Word each effect in plain language (`effect: move to quarantine`); unknown effect names fall back to today's generic text.** Nothing hidden; JSON unchanged; the documented `<n>` attempt number (CONFORMANCE R8.6) stays | Hide `effect:`/`capture:` unless `-v`. Rejected: `effect:` is the only description of some actions (`GitBackupRefs`, `GitWorktreeArchive`), and `-v` is documented as stderr diagnostics, so it must not change stdout | Leave as is | **A** |
| F7 | **Hint names a real session: `run it from an agent session or a terminal, or pass --session <id> of a live session (see 'brot session list')`.** Consequence checked: an invented `--session claude-code:abc123` silently creates `ses_1` as an active session (later presumed dead), so the hint must not invite invented IDs | Hint shows `--session <harness>:<id>` with any id. Litters the session table | Add a `--as-human` flag. Weakens the D-14 trust rule | **A** |
| F8 | `doctor` creates the DB. Violates "doctor is report-only" | **Show the missing-DB line, then the hook report from the harness configuration (no attribution section: there are no registrations to count without a database); reword: `no database at … yet: run 'brot doctor --fix' to create it; hooks record nothing until it exists` (final review W3)** | — | **B** |
| F9 | **Wording only: a v0 start prints `created the database (schema v7)` instead of `schema migrated (v0 → v7)`, and the final line no longer says `no changes` after a creation or migration** | Leave as is: the first line already tells the truth | — | **A** |
| F10 | **Add a `BROT502` row to the skill's Refusals table that separates its cases: `corrected, run the clean again` → rerun `--dry-run`, apply `[clean] policy` consent again, then clean; `recorded as gone` → report it gone; `nothing was written` / `cannot be confirmed` → report, do not retry.** A blind retry could act on a target that reappeared | Leave it out | — | **A** |
| Plugin range | Raise floor to `>=0.10.0, <0.11.0`. Forces every user to upgrade `brot` | **Widen to `>=0.9.0, <0.11.0`.** With F3 deferred no exit code changes, so no capability flag is needed; skill text marks 0.10-only wording ("brot 0.10+") | — | **B** |

## Global Constraints

- Rust `rust-version = "1.96"`; zero `unsafe`; no `tokio` (`just no-tokio`).
- `just all` passes in each task's final step; `make check` passes before Task 1.
- Error envelope stays `{"error":{"code","message","hint"}}`, one line, on stderr (CONFORMANCE R7.8).
- Exit codes stay exactly as CONFORMANCE R6.1 records. No task changes an exit code.
- `brot hook …` still exits 0 and writes nothing to stderr: no task adds output on the hook path.
- `fyi.rs` hook context text stays byte-identical (agents parse it).
- Workspace version `0.9.0` → `0.10.0`, including the path-dependency `version` pins at `Cargo.toml:19-20` and `crates/cli/Cargo.toml:10`, then regenerate `Cargo.lock`; plugin `0.2.0` → `0.3.0`.
- Every commit message follows Conventional Commits and ends with the session attribution line.
- Work happens in worktrees from `origin/main`: `../bitrot-sanitation-p26` (brot), `../bitrot-sanitation-skill-p26` (plugin).

## Review Focus

1. A usage error with global flags before the subcommand (`brot -o json object regster x`) still derives the hint `run 'brot object --help'` and prints one JSON line. Test in Task 1.
2. A hook registration of a missing path still exits 0 with empty stderr and no note. Test in Task 4.
3. `brot -q object register --type file <missing>` prints nothing on stderr; `-o json` keeps stdout pure JSON with the note on stderr. Test in Task 4.
4. A hook-registered object still shows exactly `auto-detected; verify before cleanup`. Test in Task 5.
5. A stored-`gone` worktree that git still lists stays cleanable (stale-entry prune), before and after Task 3. Test in Task 3.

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
- Produces: `fn help_path(cmd: &clap::Command, argv: &[std::ffi::OsString]) -> String` — `"brot object update"`; `"brot"` when no subcommand matched. clap's `invalid_value` error carries no `ContextKind::Usage` (clap_builder 4.6.7 `src/error/mod.rs:454-481`), so the path comes from argv: walk the tokens after `argv[0]`; a token starting with `-` is skipped, together with the next token when it names an argument of the current command (or a global) that takes a value and has no `=`; a token naming a subcommand of the current command descends; the first other token stops the walk.
- `usage_error(e: &clap::Error, path: &str) -> BrotError`; both callers at `crates/cli/src/lib.rs:407,414` pass `help_path(&cli_command, argv)`.

- [ ] **Step 1: Write failing tests** `usage_errors_carry_suggestion_values_and_path`, using `h.run_with` and matching `CliError::Failure { error, .. }`:
  - `["brot","object","regster","x"]` → message `unrecognized subcommand 'regster'; did you mean 'register'?`, hint `run 'brot object --help'`
  - `["brot","object","update","obj_1","--status","bogus"]` → message starts `invalid value 'bogus' for '--status <STATUS>'; possible values: ` and contains `active`, hint `run 'brot object update --help'`
  - `["brot","-o","json","object","regster","x"]` → same hint (Review Focus 1)
  - `["brot","frob"]` → hint `run 'brot --help'`
  - `["brot","--config","/x","object","update","obj_1","--status","bogus"]` → hint `run 'brot object update --help'` (value-taking global skipped)
  - the `-o json` case renders exactly one stderr line that parses as `{"error":{…}}` with that hint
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
- Message rule: the first applicable gate's current text, exactly as today (the blocker text including its `not evaluated` suffix; `keep` is refused in stage 1, `pipeline.rs:355-388`, so it never combines), then `; it also needs validation: run 'brot object validate {id}'` when `fresh.needs_validation` is also true. A lone needs-validation gate keeps today's text `{id} needs validation; run 'brot object validate {id}' first`.

- [ ] **Step 1: Write failing test** `stage3_names_blocker_and_validation_together`: an unattributed-registered object with an open agent blocker; `object_clean(dry_run: true)` error message ==
  `obj_1 has an unresolved blocker; resolve it or wait for it; it also needs validation: run 'brot object validate obj_1'`, code `BROT503`.
- [ ] **Step 2:** Run → FAIL (second clause missing).
- [ ] **Step 3:** Implement `gate_refusal`; stage 3 becomes `if let Some(e) = gate_refusal(id, &fresh) { return Err(e); }`.
- [ ] **Step 4:** `cargo nextest run -p bitrot-sanitation-core clean` → PASS, existing single-gate assertions unchanged.
- [ ] **Step 5:** Commit `fix(clean): name every stage-3 gate in one refusal`

### Task 3: A vanished file or directory gets an honest message (F3, option C)

**Files:**
- Modify: `crates/core/src/service/clean_fresh.rs:271-281` (the two `stale(…)` returns) and the generic `Status::Gone` arm in `crates/core/src/service/clean/pipeline.rs` (after the worktree and cloud arms at `:360-382`, which stay as they are)
- Test: `crates/core/src/service/clean/tests.rs`; update `tests/p05_writes.rs:211` and any other assertion on the old text

**Interfaces:**
- Only when the object type is `file` or `directory` **and** the stored status was live (`active`/`blocked`/`ready`) **and** the correction lands on `gone`: the message becomes `{id}: it is gone ({reason}); recorded as gone; there is nothing left to clean` (dry run: `{id}: it is gone ({reason}); a clean would record it as gone; nothing was written`). Code `BROT502` and exit 5 unchanged; no hint.
- Every other stale correction keeps `"…; corrected, run the clean again"`.
- Generic stored-`gone` refusal: `{id} is already gone; nothing to clean`, `BROT503`.

- [ ] **Step 1: Write failing tests**
  - `vanished_file_message_has_no_rerun_advice`: register a file, remove it on the fake fs, `clean --yes` → `BROT502`, message ends `recorded as gone; there is nothing left to clean`, no `run the clean again`; stored status `gone`.
  - `vanished_file_dry_run_writes_nothing`: same with `dry_run` → message ends `nothing was written`; stored status unchanged.
  - `second_clean_of_gone_file_says_already_gone`: → `BROT503`, message `obj_1 is already gone; nothing to clean`.
  - `stale_gone_worktree_still_prunes` (Review Focus 5): a worktree whose directory vanished but git lists → today's `corrected, run the clean again`, and the second clean proceeds.
  - `gone_cloud_keeps_mark_cleaned_hint`: hint text from `pipeline.rs:378` unchanged.
- [ ] **Step 2:** Run → FAIL. **Step 3:** Implement per Interfaces. **Step 4:** `cargo nextest run` → PASS after updating the old-text assertions.
- [ ] **Step 5:** Commit `fix(clean): tell the truth when a file or directory has already vanished`

### Task 4: Note an absent path at registration (F4)

**Files:**
- Modify: `crates/core/src/clean/deny.rs:310-345`, `crates/core/src/service.rs:834-840` (`prepare`) and `:603-608`, `crates/core/src/service/hook.rs:255-259` (match on `Ok(())` becomes `Ok(_)`) and `:674-680`, `Registered` at `crates/core/src/service.rs:376`, `crates/cli/src` register rendering
- Test: `crates/cli/src/tests_support.rs`

**Interfaces:**
- `check_registration_type(loc, ports) -> Result<OnDisk, BrotError>` with `pub enum OnDisk { Present, Missing, NotAPath }`.
- `Registered` gains `#[serde(skip_serializing_if = "std::ops::Not::not")] pub missing_on_disk: bool`.
- CLI `object register` (not `brot hook`) writes to stderr, unless `-q`: `warning: <path> does not exist yet; brot tracks it as active until a clean finds it missing`.

- [ ] **Step 1: Write failing tests** `register_notes_a_missing_path`: table stderr contains the note; `-q` stderr empty; `-o json` stdout parses and has `"missing_on_disk": true`; an existing path has no field and no note (Review Focus 3). `hook_registration_of_missing_path_stays_silent`: hook path → exit 0, empty stderr (Review Focus 2).
- [ ] **Step 2:** Run → FAIL. **Step 3:** Implement. **Step 4:** Run → PASS; `cargo nextest run` green.
- [ ] **Step 5:** Commit `feat(register): note when a file or directory path does not exist yet`

### Task 5: Validation list gets a heading and an honest label (F5)

**Files:**
- Modify: `crates/core/src/service/scope.rs:36,200`, `crates/cli/src/render.rs:406` (table arm of `Rendered::WithValidation`)
- Test: `crates/cli/src/tests_support.rs:985-1000` (existing label assertions)

**Interfaces:**
- New `pub const UNATTRIBUTED_LABEL: &str = "registered outside any session; verify before cleanup";` and `pub const IMPORTED_LABEL: &str = "imported; verify before cleanup";`
- `ValidationItem.label` by the source of the object's newest `hook` or `unattributed` registration: `hook` → `VALIDATION_LABEL`; `unattributed` → `UNATTRIBUTED_LABEL`; none (imported) → `IMPORTED_LABEL`. Read registrations as `crates/core/src/service.rs:1839-1847` does.
- Table render prints `needs validation ({n}):` before the items, items indented two spaces. JSON shape unchanged.
- `fyi.rs` untouched.

- [ ] **Step 1: Write failing tests** `validation_section_has_heading_and_trust_label`: an unattributed registration under `blocker list` → output contains `needs validation (1):` and `registered outside any session`; a hook registration → label `auto-detected; verify before cleanup` (Review Focus 4); an object from `db import` with no local registration → `imported; verify before cleanup`; `human_object_revived_by_hook_keeps_hook_label`: a human registration, then a hook revival of the `gone` object → `auto-detected; verify before cleanup`.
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
  | `Unlink` | `delete permanently after a verified capture` |
  | `Trash` | `move to the macOS Trash` |
  | `GitBackupRefs` | `pin backup refs under refs/brot/backup/` |
  | `GitWorktreeArchive` | `archive the worktree (HEAD backup ref, patches, untracked files)` |
  | `GitWorktreeRemove` | `remove the worktree` |
  | `GitBranchDeleteLocal` | `delete the local branch` |
  | `GhPrClose` | `close the pull request (its head branch is kept)` |
  | `MarkOnly` | `record as cleaned; nothing on disk changes` |
  | `PrintCommand` | unchanged (already rendered as `run:` / `set by:` / `then:`) |

- Line format: `  effect: {phrase}`, then ` ({k}={v}, …)` for every key except `effect`, `root` and `path` (the `path:` line already shows those). A name `effect_phrase` does not know keeps today's generic `{name} k=v` line.
- `capture:` lines are unchanged (CONFORMANCE R8.6 documents `<n>`). JSON is unchanged (it carries the raw effects); the `proceed? [y/N]` prompt uses these lines, so it reads the same way.

- [ ] **Step 1: Write failing tests** `quarantine_effect_reads_in_plain_language` (line == `  effect: move to quarantine`); `every_effect_variant_has_a_phrase` (each variant name above returns `Some`, except `PrintCommand`); `unknown_effect_keeps_generic_line`.
- [ ] **Step 2:** FAIL. **Step 3:** Implement. **Step 4:** PASS; update dry-run assertions in `tests/clean_dry_run.rs` that match `effect:` text.
- [ ] **Step 5:** Commit `feat(clean): word plan effects in plain language`

### Task 7: Unattributed hint names a live session (F7)

**Files:** `crates/core/src/service.rs:547`, `crates/core/src/service/cloud.rs:284,431`, `crates/core/src/service/db.rs:127,221`; test in the `crates/core/src/service` tests.

- [ ] **Step 1:** Failing test `unattributed_hint_names_session_route`: hint == `run it from an agent session or a terminal, or pass --session <id> of a live session (see 'brot session list')`.
- [ ] **Step 2:** FAIL. **Step 3:** One shared `const UNATTRIBUTED_HINT: &str` at the three `run it from …` sites; the two verb-specific hints become `register it from an agent session or a terminal, or pass --session <id> of a live session (see 'brot session list')` (`cloud.rs:431`) and the same with `run the import` (`db.rs:127`). **Step 4:** PASS.
- [ ] **Step 5:** Commit `fix(errors): name the live-session route in the unattributed hint`

### Task 8: Fresh-machine `doctor` shows the hook report (F8)

**Files:** `crates/cli/src/doctor.rs:66-70` (dispatch returns `DoctorReport::unchecked` before any hook check) and `:150-190` (render returns before hooks), `crates/core/src/service/doctor_hooks.rs:316-327`; `docs/design.md:785` (today excludes these sections without a database: revise it); test `crates/cli/src/tests_support.rs:1412`, `tests/cli_doctor.rs:95-99`.

- [ ] **Step 1:** Failing test `doctor_without_database_still_reports_hooks`: no DB → first line `no database at {path} yet: brot creates it on first use, or run 'brot doctor --fix'`; output also contains `hooks per harness`; DB file still absent afterwards (report-only).
  Also: `-o json` without a database carries a `hooks` object; a schema-*behind* database keeps today's `objects were not checked` behavior.
- [ ] **Step 2:** FAIL. **Step 3:** Split the harness-configuration inspection (needs no store) from the event and attribution statistics (need a store: report `no events recorded yet`). **Step 4:** PASS.
- [ ] **Step 5:** Commit `fix(doctor): report hooks on a machine with no database yet`

### Task 9: `doctor --fix` words a creation as a creation (F9)

**Files:** `crates/cli/src/doctor.rs:153-167` (`schema_line`) and `:270-280`; `DoctorReport` at `crates/core/src/service/doctor.rs:317`.

- [ ] **Step 1:** Failing test `doctor_fix_words_creation`: fresh `--fix` → first line `created the database (schema v{latest})`, last line not `no changes`; a second `--fix` → last line `no changes`; a v6 database → `schema migrated (v6 → v{latest})` unchanged; an existing empty schema-v0 file → `schema migrated (v0 → v{latest})`.
- [ ] **Step 2:** FAIL. **Step 3:** a database that was *missing* before `--fix` (`SchemaState::Missing` seen before migration; not an existing schema-v0 file, `src/sqlite.rs:391-445`) renders as creation; the final line counts a creation or migration as a change (`1 change applied`). **Step 4:** PASS.
- [ ] **Step 5:** Commit `fix(doctor): say when --fix created the database`

### Task 10: Docs, conformance, version (brot)

- [ ] `README.md` (only after `docs/readme-and-setup-guide` merges; otherwise do this step on that branch): refresh the "See It Work" dry-run/clean examples to the Task 6 effect wording; Verify step text matches Task 8.
- [ ] `CONFORMANCE.md`: R6.1 text examples for the new `gone` wording (codes unchanged); add a dated log row for v0.10.0.
- [ ] `docs/design.md` §9 stage 3 (combined gate text) and the F3 gone path; §1108 note about the registration note.
- [ ] Bump the version per Global Constraints (workspace, both path-dependency pins, `Cargo.lock`, the version snapshot); `just all` and `just test-slow` green. Known assertions to revisit: `crates/cli/src/lib.rs:694-724`, `tests/p05_writes.rs:211`, `tests/clean_dry_run.rs:130-133`, `tests/cli_evaluate.rs:91-95`, `crates/core/src/service/clean/tests.rs:987`, `tests/clean_pipeline.rs:129`, `tests/cli_doctor.rs:95-99`.
- [ ] Flip P26 tasks to `[x]`; Deliverable:
  ```sh
  brot object regster x            # error … did you mean 'register'? / hint: run 'brot object --help'
  brot object clean <vanished-id>  # … recorded as gone; there is nothing left to clean
  brot doctor                      # on a new machine: still lists hooks per harness
  ```
- [ ] Commit `docs: P26 usability docs, conformance, and v0.10.0`; push; open PR. **Do not tag yet** (Part C).

---

## Part B — companion plugin (`bitrot-sanitation-skill` v0.3.0)

### Task 11: Skill text, supported range, and `BROT502` guidance

Worktree: `git -C ~/c/bitrot-sanitation-skill worktree add ../bitrot-sanitation-skill-p26 -b feat/brot-0.10-usability origin/main` (both existing skill worktrees are merged). The plugin's **main checkout has uncommitted owner edits** (`README.md`, `docs/design.md`, `references/degraded-modes.md`, new `docs/installation.md`): never touch them; ask the owner whether to land them first, because `degraded-modes.md` overlaps this task. Version bump and `RELEASE-NOTES.md` are left to `skill-harness-release` in Part C.

**Files** (under `plugins/brot/`):
- `compat.toml`: `brot = ">=0.9.0, <0.11.0"`.
- `skills/brot/references/cleanup.md`, Refusals table:
  - `BROT503` row: on brot 0.10+, one refusal names every gate (blocker and validation together); "already cleaned" → "already cleaned or already gone".
  - New `BROT502` row (F10), by message: `corrected, run the clean again` → run `--dry-run` again, re-apply `[clean] policy` consent, then clean; `recorded as gone` (0.10+) → report it gone, nothing to restore; `nothing was written` or `cannot be confirmed` → report it to the user, do not retry. Never retry `BROT502` blindly: the target may have reappeared.
- `skills/brot/references/registration.md`: the `warning: <path> does not exist yet; …` line when registering before creating is expected; unattributed objects are labelled `registered outside any session`; the scripted route is `--session <id>` of a live session.
- `SKILL.md`: the supported-version text matches the widened range.

- [ ] **Step 1:** Make the edits.
- [ ] **Step 2:** Verify: `grep -n "BROT502\|recorded as gone" plugins/brot/skills/brot/references/*.md` shows each new text; `grep -n "0.11.0" plugins/brot/compat.toml` matches.
- [ ] **Step 3:** `just all` in the plugin worktree → PASS (`gen-check` keeps generated hook files in sync); run `skill-quality` against the worktree path, not the installed placement.
- [ ] **Step 4:** Commit `feat(brot): support brot 0.10 usability changes and explain BROT502`; push; open PR.

## Part C — release order

The README installs `brot` unpinned from git `main` (`cargo install --git …`), so merging the brot PR exposes 0.10 behavior at once. The plugin must therefore be released before the brot PR merges.

1. Merge the plugin PR and release plugin v0.3.0 with `skill-harness-release` (it bumps `plugin.meta.toml`, `harness.toml`, and `RELEASE-NOTES.md`). Its range accepts the current 0.9.0, so nothing breaks.
2. Merge the brot PR, then tag and release `brot` v0.10.0.
3. `git pull --ff-only` in both main checkouts; update the plugin per harness; run `skill-system-doctor` and `brot doctor` to confirm the live placement reads 0.3.0 and accepts 0.10.0.
4. Check both upgrade orders by hand: new plugin + old brot 0.9.0, and new brot + old plugin 0.2.0 (expect only the range warning).
5. Remove both worktrees, `git worktree prune`, `git branch -d` both branches.

## Deferred: `already-gone` exit 0 (F3 option A)

Not in P26. Requirements gathered by the Codex adversarial review (2026-12-17), for a future project:
- Trigger only on a live-to-`gone` transition of a `file`/`directory`; a stored-`gone` worktree that git lists must still prune (`pipeline.rs:360-375`).
- `plan()` returns `Result<Planned, BrotError>` and interactive `confirm-batch` calls it directly (`clean.rs:228-236,293-330`): needs a planning result enum handled on both paths.
- Batch previews must simulate earlier corrections: a missing child before its registered parent diverges between dry run and real run (`clean.rs:245-263`, `clean/contained.rs:266-312`).
- `object-cleaned` blockers stay unsatisfied by `gone` (`service/evaluate.rs:38-49`): the skill must report remaining dependencies, not treat exit 0 as cleaned.
- Needs a capability flag and a plugin outcome handler, released plugin-first.

## Final review changes

Whole-branch reviews (Fable and Codex, 78b32dd..8b14a38) found user-facing text that stated false things in reachable states. The controller's rulings, as shipped (codes, exits and the error envelope unchanged):

- **W1** Validation labels: `auto-detected; verify before cleanup` (newest local hook registration), `registered outside any session; verify before cleanup` (newest local unattributed), `imported; verify before cleanup` (only when a registration came in with a `db import`), and the new `needs validation; verify before cleanup` otherwise.
- **W2** Register warning: `warning: <path> does not exist; brot records it as gone when 'brot object clean' or 'brot doctor --fix' finds it missing`; not printed when the object is `quarantined`.
- **W3** No-database doctor: first line `no database at <path> yet: run 'brot doctor --fix' to create it; hooks record nothing until it exists`; no `no event seen` or event counts per harness; a declared harness gets `to do: run 'brot doctor --fix' first; hooks record nothing until the database exists`.
- **W4** Stored-gone refusal (generic): `{id} is recorded as gone; nothing to clean`, hint `if it is back on disk, register it again` (`BROT503`, exit 5).
- **W5** Refusal hints: a check-command refusal for a new cloud object says `run the command yourself in a terminal, without --session`; the import refusal says `run the import from an agent session or a terminal`.
- **W6** Revival hint: `from an agent session or a terminal (or with --session <id> of a live session), run 'brot object validate {id}', then delete it with the command 'brot object clean {id}' prints, then retry`.
- **W7** Archive effect: `archive the worktree (HEAD backup ref, patches, untracked files except ignored ones)`.
- **W8** Tests: the hook-path missing-file test now registers an object (its file sits outside any work tree), plus an in-process case on the `claude-code/PostToolUse.write-create.json` fixture.

Follow-up wave (owner decision 2026-12-17; M-6 hook-context labels skipped, `fyi.rs` unchanged):

- **U1** A stale correction to `gone` says `{id}: it is gone ({reason}); recorded as gone; there is nothing left to clean` (dry run: `…; a clean would record it as gone; nothing was written`) whenever stage 1's own decision (`stage1` in `service/clean/pipeline.rs`, shared with stage 2) refuses the corrected object as not cleanable: any type, a deleted branch, a worktree git no longer lists. A worktree git still lists, and one whose listing cannot be read, keep `corrected, run the clean again`. A cloud object with a check command keeps the `mark-cleaned` hint. `BROT502`, exit 5.
- **U2** The existence race reads `{id}: its existence changed while it was checked; nothing was written; check what is at its path, then run a dry run again`.
- **U3** `help_path` and `prescan_format` share one pre-parse of argv (`Prescan` in `crates/cli/src/lib.rs`) that reads `-o json`, `-ojson`, `-o=json`, `--output json`, `--output=json`, grouped shorts (`-qo json`, `-qojson`) and `--json`.
- **U4** The text plan's archive effect line drops `backup_refs` (the `pin backup refs` line lists them; the JSON effect keeps the field). The archive mode's help, config doc and FR-DEL-11 say `untracked files except ignored ones`.
- **U5** Without a database, doctor prints `hooks per harness (machine-wide):`. Cloud trust refusals use the caller's article (`an unattributed caller`, `an agent caller`).

## Review log

- 2026-12-17 Codex `gpt-6.3-astra` adversarial review: verdict *rework*, 15 findings. Verified and applied: #1-#3 (F3 deferred), #6, #7, #8, #10-#15; #4-#5 recorded under Deferred; #9 folded into Task 10.

### PR #49 review changes

- Register warning for a pinned (`keep`) object: `warning: <path> does not exist; it stays pinned (keep), so brot never records it as gone`; the gone clause is printed only for `active`, `blocked` and `ready`, and no line for `quarantined` or `cleaning`.
- `Prescan` (U3) no longer takes an option as a value-less option's value (`--config --json`, `--type --json`, `-o --json`), matching clap, so those usage errors keep the JSON envelope. An attached value (`--config=--json`) is unchanged.
- Declined: the `doctor --fix` `created` flag can be wrong if another process creates the database between the probe and the open on a brand-new machine; the only effect is one informational line, and fixing it means changing the database opener's API.
