# PROJECTS — `brot` (`smorinlabs/bitrot-sanitation`)

Milestone plan for `brot`, derived from `docs/design.md`. Requirement IDs refer to `docs/requirements.md`, and design sections refer to `docs/design.md`. The order follows decision Q27.A: harness hooks (P04) before safe delete (P05).

| Glyph | Meaning |
|---|---|
| `[?]` | Idea |
| `[ ]` | Scoped, not started |
| `[~]` | In progress |
| `[x]` | Completed |
| `[-]` | Decided not to do |
| `[>]` | Proceeded to successor |

Rules for every project:
- Tests come first: each `TS` task lands, failing, before the `T` tasks that make it pass.
- Each project ships as a minor version, tagged on `main` after merge.

---

## [x] Project P01: Scaffold from the blueprint (v0.1.0)
**Goal/Requirement**: An empty but conformant workspace that builds `brot` as one binary with SQLite bundled, following the `rs-launch-blueprint` `v0.2.0` decisions cited by NFR-4.
- Requirements: NFR-1, NFR-1a, NFR-3 (global flags), NFR-4, NFR-STO-5 (`Dirs` value).
- Design: §1.1, §12.1 global flags, §13 paths, §14 catalog skeleton, §16.

**Out of Scope**
- Any domain behavior, schema, or command beyond `--help` and `--version`.

### Tests & Tasks
- [x] [P01-TS01] `tests/workspace_edges.rs` asserts the three-package edge set (facade → core, cli; cli → core; core → nothing) and core's dependency allow-list (R02)
- [x] [P01-TS02] `assert_cmd` tests: bare `brot` prints help to stdout and exits 0; `brot --version` prints `brot <semver>`; `brot --version -o json` prints `{"version","commit","built"}`; an unknown command exits 2 with the error envelope under `--json` (R7.9, R4.6, R7.8)
- [x] [P01-TS03] `insta` snapshot of top-level `--help` (R33)
- [x] [P01-TS04] `ErrorCode` row test pins `BROT000`–`BROT902` and their exit codes (§14)
- [x] [P01-TS05] A traceability check fails if any `FR-`/`NFR-` ID in `docs/requirements.md` is missing from `docs/design.md` §17
- [x] [P01-T01] Root-package workspace: `bitrot-sanitation` (facade, `[[bin]] name = "brot"`), `crates/core`, `crates/cli`; `[workspace.lints]` with `unsafe_code = "forbid"`; `rust-version = "1.96"`, edition 2024
- [x] [P01-T02] Dependencies at the versions in design §16: `clap`, `clap_complete`, `thiserror`, `anyhow`, `signal-hook`, `serde`, `serde_json`, `etcetera`, `tracing`, `tracing-subscriber`, `rusqlite` 0.41.1 (`bundled`), `rusqlite_migration` 2.7.0; choose and pin `toml`, `shell-words`, `jiff`
- [x] [P01-T03] `deny.toml` bans (R02), `.config/nextest.toml` (R32), `justfile` (`just all` = fmt, lint, typecheck, test), `Makefile` `check` target for toolchain prerequisites
- [x] [P01-T04] CI: ubuntu and macOS legs, `msrv-floor` job, `cargo deny`; proves V7 (`bundled` builds on both)
- [x] [P01-T05] `Dirs` value (R57) and the R67 boundary in `main` (signals, broken pipe, envelope)
- [x] [P01-T06] `.claude/settings.json` `companyAnnouncements` entry (global rule), confirmed with the owner first
- [x] Regression Test Status (CI green on ubuntu, macOS, and msrv-floor 1.96 for PR #4)

### Deliverable
```bash
$ brot --version
brot 0.1.0
$ brot --version -o json
{"version":"0.1.0","commit":"<sha>","built":"<rfc3339>"}
```

### Automated Verification
- `make check` and `just all` pass on macOS and Linux CI
- `cargo deny --all-features check bans` passes
- `cargo tree -i tokio -e normal` finds nothing (R05)

### Manual Verification
- `otool -L target/release/brot` (macOS) shows no `libsqlite3` dylib

---

## [x] Project P02: Core registry (v0.2.0)
**Goal/Requirement**: Durable objects, registrations, sessions, blockers, notes, and the append-only action log in SQLite, with migrations, concurrency settings, and the `ObjectType` seam.
- Requirements: FR-OBJ-1, 2, 3, 4, 4a, 4b, 5, 5a, 5b, 6, 7, 7a, 7b, 8, 10, 11, 12 (manual record), 13 (D-7 base), 13a; FR-SES-1, 2, 3 (storage); FR-HOOK-5, 5b; FR-STAT-4; FR-CLOUD-1 (record only); NFR-STO-1, 2, 3, 5, 6.
- Design: §2, §3, §4, §5, §6.1, §10.2, §12.1 (object, blocker, session register/list/view).

**Out of Scope**
- Blocker evaluation (P03), hooks (P04), clean (P05), cloud check commands (P06).

### Tests & Tasks
- [x] [P02-TS01] `assert_store_contract` against `InMemoryStore` and `SqliteStore`: idempotent register on (type, locator), trust derivation, `needs_validation` rules, append-only trigger refuses UPDATE and DELETE (§3.6)
      `crates/core/src/store/contract.rs`, run against `InMemoryStore` (core) and `SqliteStore` (`tests/sqlite_store.rs`); the raw-SQL trigger check is SQLite-only because the port exposes no way to change or remove an entry
- [x] [P02-TS02] `proptest`: locator canonicalization is idempotent for `file`, `directory`, `branch`, `pr`, `cloud`, `custom` (contract C1)
      `crates/core/src/types/tests.rs`; found and fixed a C1 violation (a lexical `..` after a missing component landing on a symlink), now resolved to a fixed point
- [x] [P02-TS03] Migration test: a fresh database reaches `user_version` N; the backup file exists before the step runs; two racing processes write one backup and both succeed; a database newer than the binary exits 5 with `BROT501` (§4)
      `tests/migrations.rs`; the race test found that `PRAGMA journal_mode = WAL` on a new file returns `SQLITE_BUSY` without consulting `busy_timeout`, so the WAL conversion now runs under `migrate.lock`
- [x] [P02-TS04] Concurrency test (`slow`): 16 processes × 200 registrations, no lost writes (§5)
      `tests/sqlite_store.rs` `slow::concurrent_registrations`, run with `just test-slow` (not in CI)
- [x] [P02-TS05] Context resolution table test: flag → `BROT_SESSION` → harness variables; TTY gives `human`, no TTY gives `unattributed` (§10.2, FR-HOOK-5)
      `crates/core/src/context.rs` `resolution_table`
- [x] [P02-TS06] `insta` snapshots of the JSON output of `object list`, `object view`, `blocker list` (FR-STAT-4)
      `crates/cli/src/snapshots/`
- [x] [P02-T01] Schema migration 1: all tables, triggers, and indexes in design §3.2–§3.3; `meta.machine_id`
- [x] [P02-T02] `Store` port, `InMemoryStore` fake, `SqliteStore` with connection pragmas and `BEGIN IMMEDIATE` writes
- [x] [P02-T03] `ObjectType` trait, `TypeRegistry`, `register_builtin_types`; `canonicalize` and `locate` for every built-in type
- [x] [P02-T04] `derive_status` and writer-side status maintenance (§3.5)
      A hook or unattributed registration sets `needs_validation` only on a new object; an explicit registration clears it; a validated object stays valid
- [x] [P02-T05] Commands: `object register|list|view|update|note|link|validate|mark-cleaned` (manual record), `blocker add|list|resolve`, `session list|view`, with `-o json`
      `object mark-cleaned` on an object that still exists records the check and exits 5 with `BROT503`, status unchanged
- [x] [P02-T06] Logging (design §14, R58): `tracing` stderr subscriber on the `-v`/`-q`/`--debug` ladder and `BROT_LOG_LEVEL`; the hook-mode file sink stays in P04
- [x] Regression Test Status (CI green on ubuntu, macOS, and msrv-floor 1.96 for PR #6)

### Deliverable
```bash
$ brot object register ~/tmp/out.csv --type file
obj_1  file  /Users/s/tmp/out.csv  active  (human)
$ brot object register ~/tmp/out.csv --type file   # idempotent
obj_1  file  /Users/s/tmp/out.csv  active  (human, 2 registrations)
```

### Automated Verification
- `just all` passes; the store contract suite passes for both stores
- The migration fixture snapshot of `sqlite_schema` matches

### Manual Verification
- Kill `brot` mid-write (`kill -9` during a large import); the next run opens cleanly and the action log has no partial rows
- In each of the four harnesses, run `test -t 0 && echo tty || echo no-tty` from the agent's shell tool, and record whether stdin is a TTY (design §18 V9)

---

## [x] Project P07: P02 review fixes (v0.2.1)
**Goal/Requirement**: Fix the defects a post-merge code review (`/code-review xhigh` on `main` at `7a4646d`) found in the P02 code, before P03 builds on it.
- Every fix lands with a test that failed before it
- Released as patch v0.2.1; no data migration needed (no v0.2.0 database exists in use)

**Out of Scope**
- Review finding 15 (`--ref` validation and repo binding for `branch-merged` / `cloud-gone`): moved to P03, which builds the evaluator

### Tests & Tasks
- [x] [P07-T01] Refuse `INSERT OR REPLACE` onto existing `action_log` rows (migration 2, `action_log_no_replace`) — finding 1
- [x] [P07-T02] `object validate` and unpin need an `agent` or `human` caller (`BROT402`) — finding 2
- [x] [P07-T03] Strip userinfo from `scheme://` remote URLs before storing; leave scp-style addresses as is — finding 3
- [x] [P07-T04] When the working directory cannot be read, fail with `BROT101` only where a relative path must be resolved (a relative locator, a relative or omitted `--repo`, a relative blocker `--ref`), instead of resolving against `/`; absolute paths, URLs and commands that need no cwd still work — finding 4
- [x] [P07-T05] An existing final path component takes its on-disk spelling, found by inode, so `F.TXT` and `f.txt` (and, on APFS, `STRASSE.TXT` and `straße.txt`, or NFD and NFC spellings) are one object (owner decision Q1.A) — finding 5
- [x] [P07-T06] A local branch whose repository is deleted is `gone`, not a git error; a remote branch is `unknown`, because it may still exist on the server — finding 6
      Changed in v0.3.0 (P03-T08): a local branch whose repository directory is missing is `unknown` too, because a missing directory does not prove deletion (an unmounted volume looks the same). `object mark-cleaned` still finishes on it.
- [x] [P07-T07] Pin only from `active`/`blocked`/`ready`, unpin only from `keep`; `validate --keep` follows the same rule; `cleaning` refuses with `BROT508` — finding 7
- [x] [P07-T08] `brot object|blocker|session` without a subcommand is a usage error with the group's help — finding 8
- [x] [P07-T09] A present remote-tracking ref still counts as exists; the `BROT503` refusal hints at `git fetch --prune <remote>` (owner decision Q2.A) — finding 9
- [x] [P07-T10] `SqliteStore` and `InMemoryStore` primitives refuse the same writes; 15 refusal cases in the shared contract suite — finding 10
- [x] [P07-T11] A `hook`/`unattributed` revival of a `cleaned`/`gone` object needs validation again — finding 11
- [x] [P07-T12] `blocker list` hides blockers on `cleaned` and `gone` objects; the blockers stay open and apply again if the object returns — finding 12
      Decision Q3 was asked and not yet answered when this landed. Q3.A (hide) was taken as the reversible default: it writes nothing and drops no hold. The alternative, Q3.B, resolves the blockers when the object is cleaned.
- [x] [P07-T13] `status_checked_at` moves only on a status change or an existence check — finding 13
- [x] [P07-T14] SIGINT/SIGTERM interrupt the lock and busy waits, abort before commit with 130/143, and never override a committed result — finding 14
- [x] [P07-TS01] Each task above has a test shown failing before its fix
- [x] [P07-T15] Independent review of the PR before merge (a fresh agent, given the diff only). It found 8 defects, all fixed with tests: a remote branch in a deleted clone is `unknown`, not `gone`; only commands that resolve a relative path fail from a deleted working directory; `object mark-cleaned` refuses a `keep` object (`BROT503`) and a `cleaning` one (`BROT508`); `status_checked_at` moves only when a check confirms the stored status; the final path component is matched by inode, which also covers Unicode folding and normalization; a path under an unsearchable parent still registers
- [x] [P07-TS02] `make check`, `just all` and `just test-slow` pass on the integration branch; CI green
      Known limits, recorded for later: a token in a remote URL's query string is still stored; a hard-linked file typed in a spelling that is not stored can still become two objects; a relative `BROT_DB` is untested when the working directory is deleted

### Deliverable
```bash
$ brot object
error[BROT201]: 'brot object' requires a subcommand
```

### Automated Verification
- `just all` and `just test-slow` pass; the schema snapshot shows `action_log_no_replace`

### Manual Verification
- Ctrl-C a `brot object register` that is waiting on a held `migrate.lock`; it exits 130 and writes nothing

---

## [x] Project P03: Status, blockers, doctor (v0.3.0)
**Goal/Requirement**: Blocker evaluation, the D-21 related-object scope, liveness, `doctor` reconciliation, export, import, and prune.
- Requirements: FR-OBJ-4d, 5c, 7 (evaluation), 7d, 13 (D-21); FR-SES-4, 5, 7; FR-HOOK-2 (checks), 18 (`--discover`); FR-STAT-1, 2, 3, 5, 8, 9, 10; NFR-STO-4, 7; NFR-2.
- Design: §6.2 `evaluate`, §7, §8, §10.4, §12.1 (`blocker evaluate`, `doctor`, `session adopt`, `db`).

**Out of Scope**
- Session-start triggers and FYI (P04), cleaning (P05).

### Tests & Tasks
- [x] [P03-TS01] Scope tests on the §7 worked example (A, B, S, F): default scopes {1}, {1,2}, {2}, {3} plus the hint; missing link falls back to D-7; cycles terminate; `proptest` equivalence of both stores' scope walks
- [x] [P03-TS02] `doctor` report-only writes exactly one action row and no other change (FR-STAT-9); `--fix` writes the corrections
- [x] [P03-TS03] Evaluation contract (C3, C8): port failure gives `unknown`, never satisfies a blocker; types evaluate only declared conditions
- [x] [P03-TS04] Liveness: PID gone plus stale transcript gives `presumed-dead`; objects become `orphaned`; `session adopt` clears it
- [x] [P03-TS05] `db export` then `db import` round-trips; `db prune --dry-run` lists only `cleaned`/`gone` rows past the date; prune exports first
- [x] [P03-T01] `evaluate` for `path-absent`, `branch-merged`, `pr-merged-or-closed` (via `GhCli`), `object-cleaned`
      As built: `evaluate` returns true, false or unknown and never fails; a port failure, a missing or unauthenticated `gh`, and a `gh` call that runs past 30 seconds all give unknown. A `branch-merged` blocker stores the branch tip at add time and is not satisfied while the branch has no commits of its own. `open` and `satisfied` checked blockers are evaluated; false reopens a satisfied one; `blocker resolve` settles either. Known limit: a squash-merged or rebase-merged branch evaluates false (use a `pr-merged-or-closed` blocker for those). Verified against the real `gh` on 2026-11-14: a merged PR gave true, and an unauthenticated `gh` gave unknown with exit 0.
- [x] [P03-T02] D-21 recursive scope query and fork hint; FR-SES-5 cleanup state
- [x] [P03-T03] Liveness checks and `orphaned` flag; `object adopt`, `session adopt`, `session link` (human only)
      As built: the scope walk ignores evaluation-type actions (`blocker-evaluate`, `doctor`, `doctor-fix`, `check-run`, `import`, `prune`); a `presumed-dead` session that acts again is `active` again; `blocker list` also lists objects that need validation (FR-OBJ-5c). Liveness for Muse and OpenCode sessions is not checked yet (their native session lists are unverified), so those sessions are never presumed dead; `liveness.stale-after` is fixed at 6 h.
- [x] [P03-T04] `doctor` with `--fix`, `--discover`, and scope flags; the `--all` network warning
      As built: report-only `doctor` opens the database without migrating or creating it and appends one `doctor` action; on a schema-behind or missing database it writes nothing and checks no objects. `--fix` writes one `doctor-fix` action per changed object. Only `active`, `blocked` and `ready` objects become `gone`; `keep`, `quarantined`, `cleaning` and `cleaned` never do, and unknown existence never changes a status. The computed status is never `ready` yet, because type checks arrive in P05, so the deliverable below prints `computed=active`. `--discover` lists unregistered linked worktrees and local branches of repositories that already have a registered worktree or branch in scope, and never registers anything. Objects stuck in `cleaning` are reported; their recovery is P05. The per-harness hook and attribution sections are P04.
- [x] [P03-T05] `blocker evaluate`; `evaluate.triggers` config, with `scheduled` reserved
      As built: without `on-demand` in `evaluate.triggers`, `blocker evaluate` refuses with `BROT203` and `doctor` skips evaluation and says so.
- [x] [P03-T06] `db export|import|prune`
      As built: the export is one JSON document with every table; import refuses a non-empty database and keeps the target's own machine identity; prune exports first, needs `--yes` and an agent or human caller, and skips objects with a `pending` or `held` quarantine row. IDs freed by a prune are never assigned again (`id_floor.*` keys in `meta`, no schema change). The layered config loader (design §13) is in, with `evaluate.triggers` and `liveness.stale-after` read; a project file may not set either.
- [x] [P03-T07] Canonical blocker references (P07 review finding 15): `blocker add --condition branch-merged` stores the repository's common git dir, the full ref and the base, not the raw `--ref` text; `cloud-gone` validates its reference as a cloud locator. The evaluator needs these to know which repository and base to check (FR-OBJ-7 "exact reference")
- [x] [P03-T08] Fixes from the independent review of the P03 pull request (two reviewers, given the diff only). Each has a test that failed first:
      - A `branch-merged` blocker is satisfied only when the branch's work reached the base: the commits recorded when the blocker was added must be in the base (or have patch-equivalents there), and a branch that was empty when the blocker was added must have had its own commits merged by a merge commit. Moving the branch name onto the base no longer satisfies it. Known limit: work fast-forwarded into the base from a branch that was empty at add time stays unsatisfied; resolve it by hand or use a `pr-merged-or-closed` blocker.
      - Absence is proven only inside an existing directory: when the containing directory (or, for a local branch, the repository) is missing, `locate` and `path-absent` give `unknown`, and `doctor` reports "location missing" without changing the status.
      - Each evaluation result is stamped with the time its own check ran; network checks run first. The 30-second `gh` bound holds when a helper process keeps the pipes open, and SIGINT/SIGTERM stop an evaluation promptly with nothing written. Evaluation never creates or revives the caller's session.
      - `db prune` does linear work (6,000 objects: 34 s before, 0.5 s after) and closes its delete set, so it never deletes an object that a surviving object depends on. Import refuses IDs and ID floors above 2^53. Report-only `doctor` never removes SQLite side files another process left.
      - `doctor --discover` lists every candidate even when one is malformed, and prints register commands that work as printed. The fork hint survives a continued fork. Session object counts ignore objects a session only evaluated.
      - A project config file may not set `delete.quarantine-retention`.
      - Second round, found when the reviewers verified the fixes: patch equivalence can no longer prove a merge when the recorded work is a merge commit; a satisfied fresh-branch blocker stays satisfied when its branch is synced to the base (the result is `unknown`); amended or squashed work that was then merged stays unsatisfied, with advice to resolve by hand (known limit); a recorded commit that no longer exists gives `unknown` with a plain reason. Migration 3 adds indexes on `notes(object_id)`, `object_links(dst)` and `quarantine_items(object_id)`, so `db prune` stays fast when notes and links survive (24,000 objects: 55 s before, 2.6 s after). Report-only `doctor` leaves a schema-behind database file byte-identical.
- [>] [P03-T09] Known limit, carried to P05 (the deletion design defines the volume identity it needs): after a parent directory is deleted (for example `rm -rf` of a temp directory), the objects inside read as `unknown` and stay in their status until `brot object mark-cleaned <id>`. Telling a deleted directory from an unmounted volume needs the volume identity recorded at registration, which the deletion design (P05) defines.
- [x] Regression Test Status
      307 tests pass (`just all`), plus `just test-slow` and `just msrv`; CI green on macOS, Ubuntu and the MSRV floor. Two independent reviewers verified every fix against their own reproductions and reported nothing above nit level on the final head.

### Deliverable
```bash
$ brot blocker list --mine
blk_7  agent    "wait for design review"        open
blk_3  checked  pr-merged-or-closed github.com/o/x/pull/12  open · as of 09:14
$ brot doctor
obj_4  stored=blocked  computed=ready  (blk_3 satisfied: PR merged)  fix recommended
1 change; run 'brot doctor --fix' to apply
```

### Automated Verification
- `just all` passes; scope and doctor suites pass

### Manual Verification
- On a real repo: register a branch, merge its PR, run `brot doctor`, and confirm the PR blocker reports satisfied

---

## [~] Project P04: Harness hooks (v0.4.0)
**Goal/Requirement**: Automatic, fail-open registration and session tracking through `brot hook <harness> <event>` for Claude Code, Codex, OpenCode, and Muse.
- Requirements: FR-OBJ-5d, 9, 9a; FR-SES-3 (links), 6; FR-HOOK-1, 2 (PID capture), 3, 4, 5a, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19; FR-STAT-6, 7.
- Design: §5, §10, §15.

**Out of Scope**
- Writing any harness config (FR-HOOK-17). The hook declarations themselves ship in T4.

### Tests & Tasks
- [~] [P04-TS01] Capture real payload fixtures for all four harnesses; Muse via `muse plugins hook test` (FR-HOOK-10, V4)
      Captured on 2026-11-14 into `tests/fixtures/hooks/` for Claude Code 2.1.325, Muse 1.4.20 and OpenCode 2.3.0, through throwaway settings; the owner's harness configuration was checksum-verified unchanged. Findings and 17 disagreements with design §10.3 are in `docs/research/p04-hook-payloads.md`. `muse plugins hook test` replays a fixture and captures nothing, so Muse was captured from a real headless run instead.
      Still open, owner steps: Codex 0.169.0 (hooks run only once trusted, and its login cannot be isolated, so no payload was captured; the adapter is written from Codex's documentation until then); the interactive-only events (`/clear`, compaction, resume, fork) for every harness. Commands are in the research note and in `tests/fixtures/hooks/codex/README.md`. One more capture is needed for Claude Code: a `PostToolUse` for `cd sub && pwd`, to learn whether the payload's `cwd` is the directory before or after the command (the recognizer assumes before; no fixture contains a `cd`).
- [x] [P04-TS02] Adapter fixture tests: every fixture parses to the expected `HookEvent`; every output snapshot is harness-correct JSON (`insta`)
- [x] [P04-TS03] Recognizer table tests for every FR-OBJ-9 rule, including chained commands and the FR-OBJ-9a exclusion list
- [x] [P04-TS04] Fail-open tests: malformed JSON, unknown event (`pre-tool`), locked database, schema-behind database, injected panic all exit 0 and log to `hook.log`
- [x] [P04-TS05] Latency benchmark (`slow`): `post-tool-use` p95 < 100 ms, `session-end` < 1 s, over 200 runs (V1). Include a file registered in a directory with 10,000 entries: since v0.2.1 canonicalizing an existing final path component always reads the whole parent directory, whether or not its spelling matches (P07-T05; the v0.2.1 review measured 35 ms for 50,000 entries in a debug build)
      Measured 2026-11-14, debug build, macOS arm64, 200 runs each: file write in a 10,000-entry directory p95 18.1 ms; `git worktree add -b` p95 33.4 ms; a command with no candidate p95 5.0 ms; `session-end` p95 5.7 ms; `session-start` p95 8.0 ms. Not measured on Linux.
- [x] [P04-TS06] Same-process `continues` rule: links on matching PID and start time; no link when either is missing; the harness PID resolves through an intermediate shell or stays NULL (V2, V8)
- [x] [P04-TS07] Session-start FYI lists only scope objects and blockers cleared since `last_fyi_at` (FR-STAT-7)
- [x] [P04-T01] `brot hook` entry point, event model, and the four adapters
      As built: the event model and adapters are in `crates/core/src/hook/`; each adapter is a pure function from the event name, the payload and a one-variable view of the environment. The entry point always exits 0, prints nothing on stderr, logs to `hook.log`, never migrates or creates the database, and records every event in `hook_events`. The Codex adapter is written from Codex's documentation, not from captured payloads; its fixtures are in `tests/fixtures/hooks/codex/documented/`. The OpenCode plugin contract (event names and the `{"context": …}` output) is defined in design §10.3 for T4 to adopt.
- [x] [P04-T02] Recognizers and hook-source registration with `needs_validation`
      As built: the pure recognizers and the port filter are in `crates/core/src/recognize/` (rule table in design §10.3). `Services::register` is split into a canonicalize step and an in-transaction step, so the CLI and the hook use one implementation. A hook registration has source `hook` and origin `<event>:<rule>`. A cloud pattern match registers nothing until P06.
- [x] [P04-T03] Session start and end, subagent and compaction handling, PID capture, FR-HOOK-3 inferred links
      As built: every event creates or revives the sessions it names and stamps `last_event_at`; each event is one transaction. The same-process `continues` rule is Claude Code only (the Codex and Muse `/clear` flows are not captured). The harness PID is recorded for Claude Code and Muse and stays NULL for Codex and OpenCode. The only FR-HOOK-3 reader is OpenCode's fork record, read from OpenCode's own database without writing. Git spawns per event: 1 for `git worktree add`, 2 for `git worktree add -b` and for each branch rule, 0 otherwise.
- [x] [P04-T04] Session-start context render and detached background evaluation (FR-STAT-6)
      As built: at session start the hook prints one JSON line with a short text listing, for the session's related objects only, blockers that cleared since the session last looked and its still-open agent blockers (at most 25 lines); an empty context prints nothing. When `session-start` is in `evaluate.triggers` and the scope has a checked blocker, the hook starts `brot blocker evaluate --session <id> --trigger session-start` in its own process group, guarded by a per-session lock and stopped at 120 s. brot reads OpenCode's database only through an immutable open when no side files exist; the plugin can send the fork parent (`forkedFrom`) and a root `session-created` itself (docs/hook-contract.md).
- [x] [P04-T05] `doctor` sections for hook presence and trust, last event seen, and attribution per harness (FR-HOOK-5a, 9; V5, V6)
      As built: `brot doctor` has two machine-wide sections. `hooks` shows, per harness, whether a brot hook is declared, its consent state, the last event, the events and errors in the last 24 h, and the plugin version. `attribution` shows whether explicit registrations from the agent's shell resolved to a session in the last 7 days. The adapter reads only the named configuration files of each harness, read-only and bounded, looks only for a `brot hook <harness>` command, and never quotes a file. Codex trust is reported as unknown when any trust is recorded, because brot does not compute Codex's hash. Not read: project-level settings, managed hooks and OpenCode packages listed in `opencode.json`.
- [x] [P04-T06] Document the hook contract for T4: event names, the OpenCode `BROT_SESSION=opencode:<id> ` prefix, plugin-version discovery
- [x] [P04-T07] Fixes from the independent review of the P04 pull request (two reviewers, given the diff only, over three rounds). Each has a test that failed first:
      - Registrations: a branch name starting with `refs/` registers the ref git created, never the existing branch it resembles; a submodule or a `--separate-git-dir` checkout is never taken for a linked worktree; a relative working directory is unknown; `gh pr create` registers only as the last command of the line and only from its own output; text the shell did not run (`$"…"` strings, commands after `exit 0`, one heredoc form) is not read as commands; an inherited `GIT_DIR` blocks git candidates; commands over 64 KiB or 256 simple commands are not scanned. A project config file can no longer empty the user's exclusion list.
      - Sessions: a failed context render no longer rolls back the session; a session resumed and cleared again is continued again; an ended session that acts is reopened, except by a `SubagentStop`; Codex subagent events record no link until Codex is captured.
      - The hook boundary: one 1 s deadline for the whole hook run, even while stdin or stdout is blocked; nothing on stderr when `hook.log` cannot be written; `hook.log` lines carry only fixed text and codes, and the file rotates at 1 MiB; payload IDs and directories are validated; a Claude Code payload without a `tool_response` is a failed command; ignored events drain stdin.
      - The background refresh keeps the results it has at its deadline, uses the hook's database and configuration paths, and never creates a database.
      - `doctor` hook sections: a hook is declared only when `brot` is at a command position (comments, mentions and look-alikes do not count); a cap or an unparseable file gives `unknown`; mixed consent is shown as mixed; an unattributed registration is blamed on a harness only when it is the only one with events.
- [x] Regression Test Status
      516 tests pass (`just all`), plus `just test-slow` (the latency benchmark included) and `just msrv`; CI green on macOS, Ubuntu and the MSRV floor. Both reviewers verified the fixes against their own reproductions.
      Known limits: when a failing command is masked (for example `… 2>&1 | tail`) and the line exits 0, an object that already existed can be registered (it needs validation, like every hook registration); brot does not know whether Claude Code reports the directory before or after a command (see P04-TS01). (Table output of stored values is stripped of terminal control characters since v0.4.1, P08-T04.)
      Open, owner steps only: the captures listed under P04-TS01, and the Manual Verification below. The milestone's code is complete and released as v0.4.0.

### Deliverable
```bash
$ echo '<PostToolUse payload: git worktree add ../x-fix>' | brot hook claude-code post-tool-use; echo $?
0
$ brot object list --session claude-code:7f3e...
obj_9  worktree  /Users/s/c/x-fix  active  auto-detected; verify before cleanup
```

### Automated Verification
- `just all` passes; the latency benchmark is within budget on the macOS CI leg

### Manual Verification
- Install the T4 plugin in each harness, create a worktree from an agent, and confirm `brot doctor` shows the hook firing and the object registered

---

## [x] Project P08: P04 review follow-ups (v0.4.1)
**Goal/Requirement**: Close the low-severity items the last review pass of the P04 pull request left open. None can lose data or break a harness.
- Every fix lands with a test that failed before it

**Out of Scope**
- The harness captures still owed for P04-TS01 (owner steps)

### Tests & Tasks
- [x] [P08-T01] A relative `BROT_CONFIG` is resolved the same way by the hook and by the refresh child: the hook passes the child the path it actually loaded (today the child joins it to the hook's process directory, the hook to the payload `cwd`)
      As built: one resolver (`config::explicit_path`, the payload `cwd`, else the process directory); the hook gives the child the absolute path of the file it read for `BROT_CONFIG`, and removes the variable when it read none.
- [x] [P08-T02] `brot blocker evaluate --trigger session-start` run by hand without `BROT_DB` uses the default database path; today it prints nothing, evaluates nothing and exits 0
      As built: the never-create guard is on the resolved path (`BROT_DB`, else the default); with no file there it prints `warning: no database at <path>; nothing evaluated, and none created` on stderr and exits 0, as report-only `doctor` does for a missing database.
- [x] [P08-T03] `doctor` hook detection reports `unknown`, not `not-declared`, when `brot` appears as a word in a hook command or plugin file and the rule does not match (for example `if command -v brot >/dev/null; then brot hook …; fi`, `{ brot hook …; }`, `env -i brot hook …`, or a plugin that names the binary through a constant), and no longer counts a heredoc body line, a redirection target or a logged string as a declaration
      As built: hook commands are read with the recognizers' shell scanner (heredoc bodies and redirection targets are not commands); unquoted keywords, subshells and the listed wrappers' no-argument options count as command positions; a `brot` word the rule does not match gives `unknown`, and an OpenCode string inside a logging call's arguments counts for nothing (design §10.5, docs/hook-contract.md §8).
- [x] [P08-T04] Table output replaces terminal control characters in every value that came from a database row or a file (object locators, notes, blocker text), as the `doctor` table already does
      As built: every `table` row of `render.rs` and of the `db` commands has each control character, a newline included, replaced by `?` before its line end; JSON and JSONL keep the exact values, `name` prints IDs only.
- [x] [P08-T05] Review round on the four fixes above (independent review of the pull request; nothing medium or above)
      As built: a tagged template inside a logging call (`` console.log(await $`brot hook opencode x`) ``) counts as a declaration, and one brot cannot tell is tagged gives `unknown`; a newline inside a `doctor` table value no longer starts a row (every doctor row goes through the shared row writer); a by-hand `brot blocker evaluate --trigger session-start` writes nothing to `hook.log` and creates no state directory (the hook marks the child it starts with `BROT_HOOK_REFRESH=1`, and an end-to-end test proves the marked child still logs); the detection rule's known limits are listed in design §10.5 and docs/hook-contract.md §8.
- [x] Regression Test Status
      526 tests pass (`just all`), plus `just test-slow` (4 tests, the latency benchmark included) and `just msrv`. Each fix landed with a test that failed first.

### Deliverable
```bash
$ printf 'x' | brot blocker evaluate --trigger session-start
no checked blockers to evaluate in scope
```

### Automated Verification
- `just all` and `just test-slow` pass

### Manual Verification
- None

---

## [ ] Project P05: Safe delete for local and git-remote types (v0.5.0)
**Goal/Requirement**: The full sanity-pass and clean pipeline for files, directories, worktrees, local and remote branches, and PRs, with quarantine, trash, and hard modes.
- Requirements: FR-OBJ-4c, 7c; FR-DEL-1 to FR-DEL-14 (including 3a); NFR-2 (git-remote cleanup).
- Design: §2 (status rules), §3.2 (migration 4), §6.2, §6.3, §8.3 (claim recovery, `--assume-lost`), §9 (with the §9.0 threat model), §12 (`--assume-lost`, `quarantine purge <id>`), §13 (deny list, mounts, modes, project-config limits), §14 (`BROT509`).

**Out of Scope**
- Cloud deletion (OOS-4); worktree archive mode and a stored cleanup policy (T4 C-2, C-4; see design §15).

### Tests & Tasks
- [ ] [P05-T00] Gate, run before any other P05 task: two independent reviews of design §9 must report no open blocker.
      Round 1 (2026-11-14, against `7a4646d`, the §9 fixes of commit `95c9592` / PR #3) **blocked**: Codex 13 blockers, 5 majors, 1 minor (`docs/reviews/2026-11-14-s9-codex.md`); Claude 9 blockers, 4 majors, 12 minors (`docs/reviews/2026-11-14-s9-claude.md`). Triage: `docs/reviews/2026-11-14-s9-triage.md`.
      Round 2 (2026-11-14, against `43a8531`) **blocked**: Codex 11 blockers, 3 majors, 3 minors (`docs/reviews/2026-11-14-s9-codex-round2.md`); Claude 4 blockers, 12 majors, 15 minors (`docs/reviews/2026-11-14-s9-claude-round2.md`). Both confirmed that most round-1 fixes hold. Triage, with a threat model: `docs/reviews/2026-11-14-s9-triage-round2.md`.
      Branch `docs/p05-s9-design-fixes` revises the design for both rounds, and `docs/reviews/2026-11-14-s9-resolution.md` maps every finding of both rounds to its resolution and test.
      Round 3 is required: both reviewers re-review the revised §9 and its dependent sections against the §9.0 threat model. Four owner decisions are open, written with working default option A and marked "Pending owner decision" in the design: Q-A (cross-volume quarantine, departs from FR-DEL-14), Q-B (ignored files in a worktree), Q-C (what an override clears, departs from FR-DEL-9), Q-D (the threat model). The owner also approves the other departures in design §9.7 (FR-DEL-3a, FR-DEL-7 backup ref name, FR-DEL-7 push command). P05-T01 starts only when round 3 reports no open blocker and Q-A to Q-D are answered.
- [ ] [P05-TS01] `assert_object_type_contract` (C1–C9) for every built-in type against recording fakes. C4 checks removed paths against `plan.roots`, created paths against `plan.destinations`, and git administrative edits against `plan.git_admin`. C7 uses the per-type postconditions, with open, closed and merged PR fixtures (a closed PR still `locate`s as existing). C9: on every fixture whose `check` passes, `execute` succeeds; for every overridable refusal key, `execute` with the effect variant that key selects succeeds. C4 (round 2) checks the whole footprint: moves only along `plan.captures`, removals only of captured payloads and emptied attempt directories (and the root for `trash`), creations only of §9.5 quarantine directories and item paths, and git changes only to the planned refs, fetched objects, `FETCH_HEAD`, the worktree's administrative entry and `branch.<name>`
- [ ] [P05-TS02] The same contract suite against real `SystemFs`/`GitCli` in temporary repos (`slow`), with C9 fixtures for a submodule, a locked worktree, a branch pushed without an upstream and not merged into HEAD, and a remote branch already deleted on a local bare remote
- [ ] [P05-TS03] Sanity pass and deny list (steps 6b–6d): an escaping symlink refuses a recursive delete (`BROT506:escaping-symlink`); `/`, `$HOME`, a primary repo root, a path inside a primary repo's `.git` (including a root of `<repo>/.git` itself), the data dir, the database moved by `BROT_DB` with its `-wal`/`-shm` files, the user config dir, a system config file, the `BROT_CONFIG` file, a project `.brot/` directory, a `.brot-quarantine/` directory, and every default prefix refuse with `BROT505` even with `--force` and `--force-agent` and any `--override`; a deny entry reached through a symlink matches (`/etc` vs `/private/etc` on macOS, a symlinked `$HOME`); a root that is a mount point and a tree containing a mounted descendant refuse with `BROT505` and the walk does not descend; a linked worktree registered as `directory`, or contained in a `directory` plan, refuses with `BROT505`; a linked worktree registered as `worktree` is not a repo root; `deny.unprotect` in user config removes one exact entry, and the same key in project config is rejected with `BROT203`; the quarantine destination of a default-mode clean does not trip the deny list. Round 2: a symlinked `~/.ssh` prefix and a `deny.paths` entry whose final component is a symlink both match through their fully resolved form; on Linux inside `unshare -Urm`, a same-device bind mount of a protected directory under the root refuses with `BROT505` (V12), and so does a root that is a bind-mount point; an unreadable mount table refuses a recursive effect with `BROT505`; a linked worktree nested below the root of a **worktree** plan (under an ignored `.claude/worktrees/`) refuses with `BROT505`; `deny.unprotect` of a primary repository root lets a clean of that root through, including the paths inside its git directory
- [ ] [P05-TS04] Fresh status (stage 2): stale stored status refuses with `BROT502` and is corrected, with an `update` action whose `detail.source` is `clean-stage-2` (FR-OBJ-4c); a stored `ready` worktree that became dirty is corrected to `active` and refused with `BROT502`, and the next clean refuses with `BROT504:dirty-tree`; a stored `active` object whose checks pass is not refused at stage 2; a `satisfied` blocker whose condition is false again is reopened and refuses; a parent directory replaced by a symlink refuses with `BROT509` (locator form) and writes nothing; a missing parent directory (unmounted volume) refuses with `BROT502` and writes nothing; `needs_validation`, open blockers and `keep` refuse with `BROT503`; `quarantined`, `cleaned` and `gone` inputs refuse with `BROT503` at stage 1
- [ ] [P05-TS05] Quarantine (Q-A option A): same-volume item goes to `<data>/brot/quarantine/<obj-id>/<n>/<basename>` with `<n>` equal to the row ID; an item on another volume goes to `<parent>/.brot-quarantine/<obj-id>/<n>/<basename>` and nothing is copied; a pre-existing `.brot-quarantine` that is a symlink or not owned by the user refuses with `BROT509`; restore is one exclusive rename; restore refuses an occupied path with `BROT507`, including an occupant created after the last check and a dangling symlink, and the occupant survives byte-identical; restore refuses a missing parent with `BROT507`; restore refuses a `quarantine_path` outside the quarantine areas and an item in `<n>.purging` with `BROT509`; purge honors retention, renames to `<n>.purging` before deleting, stops at an `st_dev` boundary, removes empty `abandoned` item directories, and sets the object `cleaned` unless a registration arrived after `moved_at` (then §3.4 revival, with `needs_validation` for a hook registration); a re-created path with no new registration stays `cleaned`; restore and purge of the same item run concurrently and exactly one wins while the other refuses with `BROT508`, and the item is either fully restored or fully purged; a project `delete.quarantine-retention` is rejected with `BROT203`; the captured item keeps its inode, symlinks (target text), empty directories, extended attributes and, on macOS, resource forks; a process holding a file open that writes after the capture writes into the quarantined item (the §9.6 limit, asserted so a change is visible); restore and purge remove emptied `<n>/`, `<obj-id>/` and `.brot-quarantine/` directories, after which the parent directory can be cleaned; restore and purge of an item whose quarantine directory is missing (unmounted volume) refuse or skip with `BROT509` and change nothing. Round 2: two databases (`BROT_DB`) with colliding object and row IDs quarantine different basenames from one parent into `.brot-quarantine/<machine_id>/…`, and a `hard` clean or purge in one never deletes the other's held item; an attempt directory `<n>/` that already exists refuses with `BROT509`; a quarantine-path component that is a symlink or owned by another user refuses with `BROT509`; purge and `hard` delete only the recorded payload and `rmdir` the emptied wrappers, leaving a stray co-resident file in place and reported; a same-device bind mount placed inside a held item stops the purge with `BROT505` and nothing under the bind source is unlinked (Linux); `quarantine purge <id>` purges one held item regardless of age and refuses an ID with no `held` row (`BROT301`) or a locked one (`BROT508`); a `<n>.purging/` remainder is retried by the next purge without waiting for the window; an `EXDEV` rename into the central area falls back to the beside-item area after updating the `pending` row; purge never acts on a `pending` row
- [ ] [P05-TS06] Remote branch against a local bare remote: backup ref `refs/brot/backup/<obj-id>/<n>` created only if absent and recorded with its SHA in the `clean` action; a second clean of the re-registered object at unrelated history creates `<n>+1` and the first ref still resolves to the first SHA (no reliance on reflogs); the leased delete refuses with `BROT507` and reports the new head when the remote moved, both when the fetched head differs from the plan and when the lease fails; a remote with two push URLs, or a push URL whose normalized host and path differ from the recorded URL, refuses at stage 4 with `BROT504:remote-url`, and no override clears it; a `git remote set-url` after stage 4 refuses at step 10b with `BROT509`; a `url.<base>.pushInsteadOf` rewrite from `https://github.com/o/x` to `git@github.com:o/x.git` passes (normalized comparison); with `fetch.prune=true` and `remote.<r>.prune=true` set, no ref other than the one tracking ref changes (V11); a branch already deleted on the server finishes as `cleaned` with `detail` `already-absent`, backed up from the local tracking ref when one exists; a fetch failure is `BROT102` and releases. The delete addresses the remote by its name, never by the stored URL: since v0.2.1 the stored URL has its userinfo stripped (P07-T03), so it may not be usable for a push. Round 2: with forced extra mappings `remote.<r>.fetch = +refs/heads/<name>:refs/heads/saved`, `…:refs/tags/t` and `…:refs/brot/backup/<obj-id>/1`, the fetch (`--refmap=`, from the URL) changes no ref but the one tracking ref; the remote repointed with `git remote set-url` after step 10b, and again between the fetch and the push, is never contacted (the fetch and the push go to the validated URL value, which is never stored or logged); a remote with a same-named tag `refs/tags/<name>`: the full-ref push deletes only the branch, and when the branch vanished on the server between fetch and push the push is refused (`BROT507`) and the tag survives; a superproject with a submodule: the fetch does not recurse (`--no-recurse-submodules`) and no submodule ref moves; in a `--single-branch` clone the tracking ref is deleted after the push (C7); a symbolic tracking ref refuses with `BROT504:symbolic-ref`; a partial clone (blob filter, `extensions.partialclone`) refuses with `BROT504:partial-clone` and nothing is fetched or deleted
- [ ] [P05-TS07] Override gate (Q-C option A): `--force` without a TTY, or from a non-human caller, exits 4 with `BROT402`; `--force-agent` without `--reason` exits 2 with `BROT201`; a human `--force` at a TTY without `--reason` is prompted, and an empty answer or `--no-input` is `BROT205`; `--override` without `--force`/`--force-agent`, `--force` without `--override`, and a non-overridable key (`BROT504:locked`, `hidden-changes`, `unborn-head`, `checked-out`, `remote-url`) are `BROT201`; a worktree with an escaping symlink and a dirty tree, overridden with only `BROT506:escaping-symlink`, still refuses with `BROT504:dirty-tree` and the fake git records no `--force`; `--force` reaches `git worktree remove` only for a cleared `dirty-tree` or `submodules`, and exactly once; clearing `unpushed-commits`, `ignored-files` or `unmerged` selects no `--force`; the `override` action records session, trust, reason, every cleared key and the selected effect variant; a released attempt keeps its `override` action; `object list` shows `! overridden` while any `override` action exists
- [ ] [P05-TS08] `--dry-run` is read-only (C5, §9.3): its output equals the executed plan; with a stale stored status, with `--force-agent --override …`, with an unknown calling session, with a pending migration (`BROT501`, no backup written), and at a TTY without `--yes` (no prompt, no `BROT205`), the logical database content (every table, compared by query, not by file bytes: SQLite may create its own `-wal` and `-shm` sidecar files on a read-only open, which hold no registry content and are not counted), the backups directory, `hook.log`, every git ref (`git for-each-ref`), the worktree index file, and `FETCH_HEAD` are unchanged afterwards; with no database file at all, every ID is `BROT301` and no file or directory is created; no `check-run` action is written and check-command blockers print `not evaluated`; every git call carries `GIT_OPTIONAL_LOCKS=0`; no `git fetch` runs. Round 2: in a partial clone with promised objects missing, a dry run fetches nothing (every local git call carries `GIT_NO_LAZY_FETCH=1`, checked through the child environment and the object store, not only top-level port calls); the printed plan shows the quarantine `<n>` as a placeholder and otherwise equals the executed plan
- [ ] [P05-TS09] Claim race and `cleaning` guard: a blocker added after stage 3 makes step 10a refuse with `BROT508`; `blocker add`, `object validate`, `object validate --keep`, `object update --status keep|active`, `object mark-cleaned`, `object restore`, `object register` (with and without `--blocked-by-*`), a registration of a new path inside the object's roots, and a second `object clean` against a `cleaning` object all refuse with `BROT508`; the same registrations through `brot hook` record nothing, log to `hook.log` with `outcome=error`, and exit 0. Round 2: an object registered under the roots between step 6e and step 10a makes the claim refuse with `BROT508` (set comparison)
- [ ] [P05-TS10] Crash recovery (§8.3): kill the process at every point of no return and between every pair of steps from 10a to 10d, for `quarantine`, `hard`, `trash`, `worktree`, local branch, remote branch and PR. `doctor --fix` reaches the table's outcome in each case, never leaves an object in `cleaning`, and loses no data: claim before the move (`abandoned`, prior status); after the capture rename (`held`, `quarantined`); original re-created after the capture (`held`, re-created path reported); both absent in `quarantine` mode (`abandoned`, then `gone`) and in `hard` mode (`purged`, `cleaned`); `hard` interrupted mid-deletion (`<n>.purging` finished); local branch transaction committed or not; remote branch with backup ref and no tracking ref (`cleaned`) and with tracking ref (released). Restore killed after its rename (`restored`) and purge killed mid-deletion (`purged`); a `held` row with both paths absent (`purged`, `missing`). After each released recovery, a second `object clean` is not `BROT508`. With the volume holding an item or a `.brot-quarantine/` unmounted, `doctor --fix` reports the claim or `held` row and changes nothing, then recovers it after the volume returns. A `cleaning` object without a claim row ends as `active` with `needs_validation`. A `hard` remainder whose deletion fails again ends as `held` + `quarantined`. Tampering with a `held` item is a documented limit (design §9.6) and is not detected. Round 2: a file replaced after step 10b and captured, then the process killed before verification: the row stays `pending` without `verified_at`, `quarantine purge` never touches it, and `doctor --fix` moves it back (or, with the original occupied, reports it until `object restore` or `--assume-lost`); a kill right after the claim commits, before any quarantine area exists on a second volume: `doctor --fix` releases without any directory being created by hand; the volume holding a `.brot-quarantine/` unmounted (mount root absent from the mount table): reported, unchanged; the same directories deleted on a mounted volume, for a `pending` claim and for a `held` row: `doctor --fix` ends both by the both-absent and missing rules, and `quarantine purge` then exits 0; `doctor --fix --assume-lost` ends what remains; claim row missing with `pending` row present, `pending` row missing with claim present (original present and absent), and both missing each reach their own row of the §8.3 missing-rows table; a crash after a restore or purge commits but before its `rmdir`s: the next `doctor --fix` removes the empty directories and the parent can be cleaned; a verified worktree capture killed before `repair`, after `repair`, and after `git worktree remove` reaches move back + release, move back + release, and `cleaned`; brot killed with SIGKILL while a mutating `git` child is paused: the lock stays held (inherited descriptor), `doctor --fix` reports a live operation and guarded writes refuse with `BROT508` until the child exits
- [ ] [P05-TS11] Worktree (§6.2): with `status.showUntrackedFiles=no` set, an untracked file still refuses (`BROT504:dirty-tree`), and a file created after stage 4 makes `git -c status.showUntrackedFiles=all worktree remove` refuse; a locked worktree refuses with `BROT504:locked` and no override passes `--force` twice; an initialized submodule refuses with `BROT504:submodules`; a `skip-worktree` path that exists on disk and an `assume-unchanged` entry refuse with `BROT504:hidden-changes`, while a sparse checkout whose `skip-worktree` paths are absent passes; an unborn HEAD refuses with `BROT504:unborn-head` (not a pass from empty `rev-list` output); an ignored `.env` refuses with `BROT504:ignored-files` and is deleted only with that override, while ignored entries under `target/` and `node_modules/` do not refuse (Q-B option A); a detached HEAD whose commit is only on a stale `origin/topic` passes the check and its HEAD is pinned under the backup ref, which still resolves after `git fetch --prune` and `git gc --prune=now`; no other worktree's metadata changes. Round 2: a worktree paused in `git rebase -i --autostash` (stopped at `break`), and worktrees with `MERGE_HEAD`, `CHERRY_PICK_HEAD`, `REVERT_HEAD`, `BISECT_LOG`, `sequencer/` or `MERGE_AUTOSTASH`, refuse with `BROT504:operation-in-progress` (not overridable), and the autostash commit still resolves; a commit made in the worktree after the HEAD backup ref is created is caught in the captured location (HEAD differs) and the worktree is moved back; an ignored `.env` outside the disposable list created after step 10b is caught by the check in the captured location and moved back; a partial-clone repository refuses with `BROT504:partial-clone`
- [ ] [P05-TS12] Contained and overlapping objects (step 6e, step 10a): a directory containing a registered `keep` child, a child with an open blocker, a `needs_validation` child, a `quarantined` child and a registered dirty worktree each refuses with `BROT503` naming the child, even with `--force-agent` and every `--override`; a child that is `cleaned` or `gone` does not refuse; a child in `cleaning` refuses with `BROT508`; two concurrent cleans of a parent and its child let exactly one claim succeed and the other refuse with `BROT508`. Round 2 (corrected): a `quarantined` child whose item lies outside the plan's roots does not refuse; an object of another type at the same path (a `directory` object and a `worktree` object for one directory) passes step 6e when it is not `keep`, blocked or `needs_validation`, and step 10d marks it `cleaned` with the reason `cleaned with obj_<id>`; the same-path object that is `keep` refuses with `BROT503`; a `keep` child registered under another spelling (`/private/tmp/Job/out.csv` before `/private/tmp/job` existed, case-insensitive volume) is found by `(st_dev, st_ino)` and refuses with `BROT503`
- [ ] [P05-TS13] Capture, then verify (steps 10b–10c) with a fault-injecting `FakeFs` and on real `SystemFs`: a path modified, added, removed or replaced after step 6a refuses with `BROT509`, releases, restores the prior status and calls no effect; an ancestor replaced by a symlink after step 10b, and an entry swapped between step 10b and the capture, are caught after the capture, moved back by exclusive rename, and refuse with `BROT509`; when the move back finds the original path re-occupied, nothing is deleted, the row is `held` and the object `quarantined`; `hard` mode deletes from the brot-owned `<n>.purging` path only, so a path swapped at the original location after verification survives. Round 2: the root entry's ctime, changed by the capture rename, does not fail verification for a `file` or a `directory` object, while a changed ctime of a descendant does; an I/O error injected during the post-capture re-walk moves the item back before releasing (never `abandoned` with the item moved); a failed move back leaves the row `pending` without `verified_at` and the object `cleaning`, and no later purge deletes it
- [ ] [P05-TS14] Release path and signals: each effect failure before its point of no return (`BROT101`, `BROT102`, `BROT103`, `BROT401`, `BROT507`) restores the prior status, deletes the claim row, marks a `pending` row `abandoned`, appends a `clean` action with `outcome` `released`, and a second clean is not `BROT508`; SIGINT and SIGTERM before a point of no return release and exit 130 / 143; after one they finish step 10d and exit 130 / 143; an error or signal mid-`hard`-deletion ends the claim as `quarantined` with the row `held` over the `<n>.purging` remainder, and `object restore` then refuses with `BROT509`; step 10d refuses with `BROT508` when its claim or `pending` row is missing, and the object is then ended by `doctor --fix`'s no-claim-row rule. Round 2: removing only the `pending` row, only the claim row, and both, are three separate cases, each asserted against its own row of the §8.3 missing-rows table
- [ ] [P05-TS15] Per-object lock: with a clean paused between steps 10a and 10c (a test hook in the fake), `doctor --fix`, `object restore`, `quarantine purge` and a second `object clean` change nothing (doctor reports a live operation; the others refuse with `BROT508` or skip and report); after the paused process is killed, the OS frees the lock and `doctor --fix` recovers. Round 2: a `git` child spawned by a clean inherits the lock descriptor; after brot is killed the lock stays held until the child exits; a fetch or push that hits the 120 s timeout is killed with its whole process group before the claim is released; two processes with the same `BROT_DB` and different `XDG_DATA_HOME` take the same lock file `<db-dir>/locks/obj_<id>.lock`
- [ ] [P05-TS16] Status-by-command table: one table-driven test per cell of design §9.4, for every command and every stored status, asserting the result or the exact code and that a refusal changes nothing. Round 2: includes the `quarantine purge <id>…` and `doctor --fix --assume-lost <id>` rows, the `gone` worktree with a stale administrative entry, and `object restore` of a crashed claim's `pending` row
- [ ] [P05-TS17] Local branch: brot backs up commit A, another process advances the branch to B before the `update-ref` transaction, and the transaction fails, creates no backup ref, deletes nothing, and refuses with `BROT509` (real git, `slow`); a branch checked out in any worktree refuses with `BROT504:checked-out`; a branch pushed without an upstream and not merged into HEAD passes brot's check and is deleted, with its backup ref; the `branch.<name>` config section is removed, and a failure to remove it is recorded, not raised. Round 2: `refs/heads/<name>` replaced, after step 10b, by a symbolic ref to `refs/heads/valuable` at the same SHA: stage 4 or step 10b refuses with `BROT504:symbolic-ref`, and with the check bypassed in a fake the `option no-deref` transaction still deletes only the symbolic ref and `valuable` survives; a branch named by another worktree's `rebase-merge/head-name`, `rebase-apply/head-name` or `BISECT_START` refuses with `BROT504:checked-out`; the base is the upstream remote's `HEAD` target when present, else the primary worktree's HEAD, and with neither only the "on a remote" test passes
- [ ] [P05-TS18] Existence precedence (§2): a `keep` object whose path is moved away stays `keep` through `object clean` stage 2 and `doctor --fix`, and is still `keep` when the path returns; a `quarantined` object with its original absent stays `quarantined`; `cleaning` and `cleaned` objects are never changed to `gone`; only `active`, `blocked` and `ready` become `gone`
- [ ] [P05-TS19] Modes (FR-DEL-10, 12, 13): mode precedence is flag, then per-type key, then global key, then `quarantine`; `trash` on Linux is `BROT203`; a project config with `delete.mode = "hard"`, `[delete.mode-by-type] directory = "hard"`, `delete.worktree-disposable` or `evaluate.triggers` is rejected with `BROT203`; `hard` removes the item immediately (no `held` row remains, the row is `purged`); `trash` on macOS moves the item to the Trash and runs step 10b but no capture
- [ ] [P05-TS20] Confirmation and batches (FR-DEL-6, FR-DEL-8, R6.3, R8.1): an unregistered ID is `BROT301`, exit 3, nothing written; with no TTY and every check passing, the clean runs with no prompt and succeeds; at a TTY without `--yes` it prompts on stderr; `--no-input` without `--yes`, a declined prompt and an empty answer are `BROT205`; with several IDs the command continues past a failed object and exits 1; with one ID it exits with that object's code; `--fail-fast` stops at the first failure with its code
- [ ] [P05-TS21] Network policy (NFR-2): recording fakes assert that network calls happen only in step 2c (blocker evaluation), the stage-5 PR state read, and step 10c (`git fetch`, `git push`, `gh pr close`), per type; none in `canonicalize`, `locate`, `check` or `plan_clean` for git types; none after a refusal. Round 2: with a real partial clone, git calls in stages 2–9 and in the local steps of stage 10 make no network connection and write no object (`GIT_NO_LAZY_FETCH=1`), observed through the object store and a remote that logs connections
- [ ] [P05-TS22] Writes per refusal: for every refusal code of every stage, the database difference equals exactly the stage's "May write" column in design §9.1 (stage 2: the correction or blocker states only; stages 1 and 3–9: nothing; step 10b and effect failures: the release only)
- [ ] [P05-TS23] `GitCli` rules: `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_COMMON_DIR`, `GIT_OBJECT_DIRECTORY` and `GIT_NAMESPACE` set in the parent do not reach the child; `GIT_TERMINAL_PROMPT=0` is set; a fetch or push that exceeds 120 s is killed and is `BROT102`; a call that exits non-zero with empty stdout is `BROT103`, never a pass; `GIT_NO_LAZY_FETCH=1` on every local-only call and not on the fetch or the push; `LC_ALL=C` on every call; a timed-out call's whole process group is killed
- [ ] [P05-TS24] Migration 4: a fixture database at version 3 migrates to the `clean_claims` table and the `quarantine_items_one_live` index (`insta` schema snapshot); a second `pending`/`held` row for one object is refused; a `proptest` over random clean, release, recovery and crash sequences asserts that a `clean_claims` row exists exactly while its object is `cleaning`
- [ ] [P05-TS25] Worktree capture, end to end on real git (`slow`): effects run in the §6.2 order (backup ref, capture rename, verify in the captured location, `git worktree repair <captured>`, `git -c status.showUntrackedFiles=all worktree remove <captured>`, empty-directory removal); a worktree with its branch checked out and a detached one both end `cleaned` with the administrative entry gone and the backup ref resolving; a check failing in the captured location moves the directory back, runs `git worktree repair <original>`, and `git worktree list` shows the original path again, not `prunable`; `git worktree remove` refusing in the captured location (untracked file created after verification, no override) moves back and releases; a `gone` worktree with a stale administrative entry is cleaned by dropping the entry only, after its HEAD is backed up
- [ ] [P05-TS26] `doctor --fix --assume-lost <id> --reason <text>`: refused for a `hook` or `unattributed` caller (`BROT402`), without `--reason` (`BROT201`), with the lock held (`BROT508`), and for an object a plain `doctor --fix` can end (`BROT503`); for a claim whose volume is gone for good, a capture whose original stays occupied, a `held` row whose remainder cannot be deleted, and a row outside the quarantine areas, it ends the row as `abandoned`, deletes the claim row, sets the status from `locate` (`active` with `needs_validation`, or `gone`), records a `doctor-fix` action with `assume_lost`, and deletes or moves no file
- [ ] [P05-TS27] Threat-model limits (design §9.6) are asserted, not hidden: a writer with a file open writes into the quarantined item after capture; under a cleared `dirty-tree`, a file created in the captured worktree after verification is deleted by `git worktree remove --force`; a disposable ignored file created after verification is deleted. Each test pins today's documented behavior so a change is visible
- [ ] [P05-T01] `check`, `plan_clean`, `execute` for `file`, `directory`, `worktree`, `branch` (local and remote), `pr`, per design §6.2. Starts with the V10 spike: confirm `rustix` exposes the exclusive rename on Linux and macOS
- [ ] [P05-T02] Sanity-pass stage and deny-list merge rules (§9 stage 6, §13)
- [ ] [P05-T03] `object clean` pipeline, stage-10 claim and `BROT508`, TTY confirmation, overrides, per-item results (R6.3)
- [ ] [P05-T04] Delete modes, `object restore`, `quarantine list|purge`, `doctor --fix` recovery for `cleaning` and for `held` rows; `trash` on macOS only
- [ ] [P05-T05] Migration 4 (`src/migrations/004_clean_claims.sql`): the `clean_claims` table and the `quarantine_items_one_live` index; store methods for claim, finish and the one release path (§9 stage 10), used by a step-10b refusal, effect errors and signals
- [ ] [P05-T06] Per-object advisory lock `<data>/brot/locks/obj_<id>.lock` (`File::try_lock`), taken by `object clean` (steps 10a–10e), `object restore`, `quarantine purge` and `doctor --fix`
- [ ] [P05-T07] Capture, then verify: the step-6a identity and manifest, the step-10b re-walk, the exclusive rename through `rustix` (no fallback), capture and move-back in step 10c, the volume-side `.brot-quarantine/` (Q-A option A), and `hard` through `<n>.purging`
- [ ] [P05-T08] Deny-list canonicalization (both forms of every entry), the extra protections (resolved database path, config files, `.git` internals, `.brot-quarantine/`, linked worktrees in path plans), mount-point refusal, and the project-config restrictions of §13
- [ ] [P05-T09] Override surface (Q-C option A): refusal keys, collected overridable refusals, `--override <key>`, the human reason prompt, effect-variant selection, and the `override` action's `detail`; update `CONFORMANCE.md` for the new flag
- [ ] [P05-T10] Status-by-command table (§9.4): the `BROT508` and `BROT503` guards in every writer, including `object register`, `mark-cleaned` on `quarantined`, and the hook route
- [ ] [P05-T11] Git effects: `git update-ref --stdin` transactions, per-attempt backup refs, the pinned fetch, the one-push-URL rule, the worktree checks (locked, submodules, hidden changes, unborn HEAD, ignored files with `delete.worktree-disposable`), and the `GitCli` environment, timeout and exit-status rules
- [ ] [P05-T12] Stage 2 freshness: locator re-canonicalization, re-evaluation of `satisfied` blockers, the one-directional type-check correction, missing-parent as unknown, and the read-only database open under `--dry-run`
- [ ] [P05-T13] Worktree capture-then-verify (design §6.2 "Worktree effects"): capture rename, verification in the captured location, `git worktree repair`, removal, move back with repair, and the stale-entry plan for a `gone` worktree
- [ ] [P05-T14] Quarantine namespace and ownership (§9.5): `<area>/<machine_id>/<obj-id>/<n>/`, exclusive attempt directories, component validation without following symlinks, payload-only deletion, the `EXDEV` fallback, and the empty-directory sweep on every exit path and in `doctor --fix`
- [ ] [P05-T15] Migration 4 capture evidence (`verified_at`, expected identity and manifest hash, parent identity, mount root) and the §8.3 recovery tables (missing rows, captures, other claims, `held` rows)
- [ ] [P05-T16] Git hardening (§6.2): `--refmap=` and `--no-recurse-submodules` on the fetch, fetch and push to the validated URL value, the full-ref push, `option no-deref` and the `symbolic-ref` refusal, the explicit tracking-ref delete, the `partial-clone`, `operation-in-progress` and wider `checked-out` refusals, `hidden-changes` for existing paths only, normalized URL comparison, the branch base, `GIT_NO_LAZY_FETCH=1`, lock-descriptor inheritance and process-group kill
- [ ] [P05-T17] Mount detection and deny-list resolution (§9 steps 6c–6d, §13): mount table plus `STATX_MNT_ID` on Linux (V12), refusal when the table is unreadable, deny entries in written and fully resolved form, nested linked worktrees in every plan, and `deny.unprotect` covering a root's git directory
- [ ] [P05-T18] New command surface (§12): `brot doctor --fix --assume-lost <id> --reason <text>` and `brot quarantine purge <id>…`, with their rows in the status-by-command table (§9.4) and `CONFORMANCE.md`
- [ ] Regression Test Status

### Deliverable
```bash
$ brot object clean obj_9 --dry-run
plan for obj_9 (worktree /Users/s/c/x-fix):
  git update-ref refs/brot/backup/9/1 <HEAD>
  git -c status.showUntrackedFiles=all worktree remove /Users/s/c/x-fix
checks: clean tree ✓  commits on remote ✓  no ignored files ✓  blockers resolved ✓  deny list ✓
$ brot object clean obj_9
obj_9  cleaned
```

### Automated Verification
- `just all` passes; contract suites pass on fakes and on real adapters

### Manual Verification
- Clean a real merged worktree and branch from an agent session with no TTY; confirm no prompt, correct log entries, and a working `refs/brot/backup/<id>/<n>`

---

## [ ] Project P06: Cloud resources and check commands (v0.6.0)
**Goal/Requirement**: Cloud objects with printed delete commands and optional user-supplied check commands, under the FR-CLOUD-7 safety rules.
- Requirements: FR-CLOUD-1 to FR-CLOUD-7; FR-OBJ-12 (with check); NFR-2a.
- Design: §11.

**Out of Scope**
- Built-in provider checks and executing cloud deletes (OOS-4, Q-EXT).

### Tests & Tasks
- [ ] [P06-TS01] Only `human` trust can set or change a check command; others exit 4 with `BROT402`
- [ ] [P06-TS02] Check command runs as argv with no shell, honors the timeout, and maps exit 0, 1, other, and timeout to exists, gone, unknown, unknown
- [ ] [P06-TS03] No hook code path can reach `CommandPort` (FR-CLOUD-7d)
- [ ] [P06-TS04] `object clean` on a cloud object prints `delete_command` and executes nothing
- [ ] [P06-TS05] After a cloud `PrintCommand` plan, the object's final status is not `cleaned`: printing the delete command proves nothing was deleted (design §6.2; Claude review "not assessed")
- [ ] [P06-T01] Cloud registration flags (`--provider`, `--account`, `--region`, `--resource-type`, `--resource-id`, `--delete-command`, `--check-command`)
- [ ] [P06-T02] `cloud-gone` condition, `doctor` and `mark-cleaned` integration, `check-run` logging
- [ ] Regression Test Status

### Deliverable
```bash
$ brot object clean obj_12
obj_12 is a cloud resource; brot does not delete it. Run:
  gcloud run services delete api --project my-proj --region us-central1
then: brot object mark-cleaned obj_12
```

### Automated Verification
- `just all` passes

### Manual Verification
- Register a real throwaway cloud resource with a check command, delete it by hand, and confirm `mark-cleaned` verifies it is gone
