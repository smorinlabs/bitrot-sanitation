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

## [ ] Project P09: P06 review follow-ups (v0.6.1)
**Goal/Requirement**: Close the two P06 review findings that touch code released in `v0.4.1`, left out of the P06 pull request.
- Every fix lands with a test that failed before it

**Out of Scope**
- Changes to who may set or change a delete command, and the pseudo-terminal route past the human-only gate (owner decisions and a D-14 limit, P06 review F3, F4); unrecorded check commands are already refused in P06

### Tests & Tasks
- [ ] [P09-T01] The database, its backups and export files are created with mode 0600 (P06 review F13: they hold every check command's argv and up to 4096 bytes of each output stream; `hook.log` is already 0600)
- [ ] [P09-T02] The shared table row writer also replaces the invisible and direction-changing code points U+00AD, U+034F, U+061C, U+115F, U+1160, U+180E, U+200B to U+200F, U+2028, U+2029, U+202A to U+202E, U+2060 to U+2069, U+206A to U+206F, U+3164, U+FE00 to U+FE0F, U+FEFF, U+FFA0 and U+E0000 to U+E0FFF (P06 review F14; P06 command lines already print only printable ASCII)
- [ ] [P09-T03] Error and warning lines on stderr replace control characters as table rows do (P06 review F8 on stderr: a `BROT503` message can carry a stored locator's newline and escape sequence)
- [ ] [P09-T04] Decide whether check commands run with a fixed working directory (P06 review F2 residual: an interpreter's script argument or `/usr/bin/env name` still resolves against the caller's directory and `PATH`)
- [x] [P09-T05] The forbidden-name scan in `tests/hook_no_commands.rs` also covers `std::process` in the core-side hook modules, and keeps the facade exceptions explicit (P06 review F17)
      As built in P06 (`afc46b2`): `NO_PROCESS` is checked in every hook-path module except `src/hook.rs` and `src/refresh.rs`; adding `use std::process::Command;` to `crates/core/src/service/hook.rs` fails the test (checked in round 2)
- [ ] [P09-T06] Find the newest `import` action with a targeted store query; today each `object clean` and each check run reads the whole action log for it (P06 review round 2, coordinator's reading of `Provenance::read`)
- [ ] [P09-T07] `doctor --fix` and `object mark-cleaned` say on screen when a check command was refused and why; today `doctor --fix` prints `ok` and `mark-cleaned` prints only `[not verifiable]`, and the reason appears only in `doctor -o json`, in `blocker evaluate` and in the stored reason (P06 review round 3)
- [ ] [P09-T08] No "running the check command" notice when a pending signal cancels the start (P06 review round 3)
- [ ] [P09-T09] Decide what the object's source label shows after `db import`: it still reads `(human)` from imported registration rows, while `set by:` says `imported by …` (P06 review round 3)
- [ ] Regression Test Status

### Deliverable
```bash
$ stat -f '%Lp' "$BROT_DB"
600
```

### Automated Verification
- `just all` and `just test-slow` pass

### Manual Verification
- None

---

## [ ] Project P05: Safe delete for local and git-remote types (v0.5.0)
**Goal/Requirement**: The full sanity-pass and clean pipeline for files, directories, worktrees, local and remote branches, and PRs, with quarantine, trash, and hard modes.
- Requirements: FR-OBJ-4c, 7c; FR-DEL-1 to FR-DEL-14 (including 3a); NFR-2 (git-remote cleanup).
- Design: §6.2, §6.3, §9, §13 (deny list, modes).

**Out of Scope**
- Cloud deletion (OOS-4); worktree archive mode and a stored cleanup policy (T4 C-2, C-4; see design §15).

### Tests & Tasks
- [ ] [P05-T00] Gate, run before any other P05 task: two independent reviews of the design §9 clean-pipeline fixes made in commit `95c9592` (PR #3). The fixes cover the stage-10a claim and `BROT508`, `pending` quarantine rows with `doctor --fix` recovery, cross-volume restore, read-only `--dry-run`, and the worktree checks (`--untracked-files=all`, no `git worktree prune`, `--force` only after an override). None of these fixes has been reviewed since PR #3 merged.
      1. Codex (astra) adversarial review of §9 against `main`.
      2. Claude (Fable) review of §9 against `main`.
      Fix every verified finding in `docs/design.md` and in the P05 tests below before P05-T01 starts. Both reviews must report no open blocker.
- [ ] [P05-TS01] `assert_object_type_contract` (C1–C8) for every built-in type against recording fakes
- [ ] [P05-TS02] The same contract suite against real `SystemFs`/`GitCli` in temporary repos (`slow`)
- [ ] [P05-TS03] Sanity pass: an escaping symlink refuses a recursive delete; `/`, `$HOME`, a primary repo root, the data dir, and every default prefix refuse even with `--force` and `--force-agent`; a linked worktree is not a repo root; `deny.unprotect` in user config removes one exact entry, and the same key in project config is rejected with `BROT203`
- [ ] [P05-TS04] Stale stored status refuses with `BROT502` and is corrected (FR-OBJ-4c); `needs_validation` and open blockers refuse with `BROT503`
- [ ] [P05-TS05] Quarantine: same-volume rename, cross-volume copy-verify-delete, restore of both (cross-volume restore copies, verifies, then removes the quarantine copy), restore refuses an occupied path, purge honors retention
- [ ] [P05-TS06] Remote branch: backup ref created, leased delete refuses when the remote head moved (`BROT507`), using a local bare remote. The delete addresses the remote by its name, never by the stored URL: since v0.2.1 the stored URL has its userinfo stripped (P07-T03), so it may not be usable for a push
- [ ] [P05-TS07] Override gate: `--force` without a TTY exits 4; `--force-agent` without `--reason` exits 2; every override is logged and marked in `object list`
- [ ] [P05-TS08] `--dry-run` output equals the executed plan and has no side effects (C5): with a stale stored status and with `--force-agent`, the database file is byte-identical afterwards
- [ ] [P05-TS09] Claim race: a blocker added after stage 3 makes stage 10a refuse with `BROT508`; `blocker add`, `object validate --keep`, and a second `object clean` against a `cleaning` object refuse with `BROT508`; so does `object register --blocked-by-*` on a `cleaning` object, which inserts blockers without going through `blocker add` (found in P07)
- [ ] [P05-TS10] Crash recovery: kill the process after the claim, after a same-volume rename, and mid copy-verify-delete; `doctor --fix` reaches `abandoned`, `held`, or report-only respectively, and loses no data
- [ ] [P05-TS11] Worktree: with `status.showUntrackedFiles=no` set, an untracked file still refuses (`BROT504`); ignored files appear in the plan; no other worktree's metadata changes; a `--force` override passes `--force` to `git worktree remove`
- [ ] [P05-T01] `check`, `plan_clean`, `execute` for `file`, `directory`, `worktree`, `branch` (local and remote), `pr`
- [ ] [P05-T02] Sanity-pass stage and deny-list merge rules (§9, §13)
- [ ] [P05-T03] `object clean` pipeline, stage-10 claim and `BROT508`, TTY confirmation, overrides, per-item results (R6.3)
- [ ] [P05-T04] Delete modes, `object restore` (both methods), `quarantine list|purge`, `doctor --fix` recovery for `cleaning`; `trash` on macOS only
- [ ] Regression Test Status

### Deliverable
```bash
$ brot object clean obj_9 --dry-run
plan for obj_9 (worktree /Users/s/c/x-fix):
  git worktree remove /Users/s/c/x-fix
checks: clean tree ✓  commits on remote ✓  blockers resolved ✓  deny list ✓
$ brot object clean obj_9
obj_9  cleaned
```

### Automated Verification
- `just all` passes; contract suites pass on fakes and on real adapters

### Manual Verification
- Clean a real merged worktree and branch from an agent session with no TTY; confirm no prompt, correct log entries, and a working `refs/brot/backup/<id>`

---

## [x] Project P06: Cloud resources and check commands (v0.6.0)
**Goal/Requirement**: Cloud objects with printed delete commands and optional user-supplied check commands, under the FR-CLOUD-7 safety rules.
- Requirements: FR-CLOUD-1 to FR-CLOUD-7; FR-OBJ-12 (with check); NFR-2 clause (a).
- Design: §11.
- As built: P06 was built before P05, which waits on an owner decision. Until P05, `object clean` handles only cloud objects (it prints their delete command) and refuses every other type with `BROT201`; no deletion, quarantine or git effect exists yet.

**Out of Scope**
- Built-in provider checks and executing cloud deletes (OOS-4, Q-EXT).

### Tests & Tasks
- [x] [P06-TS01] Only `human` trust can set or change a check command; others exit 4 with `BROT402`
      As built: `service/cloud/tests.rs` (every non-human trust, at registration, re-registration and `object update`, timeout included; nothing written), `tests_cloud.rs` and `tests/cli_cloud.rs` (no terminal: exit 4)
- [x] [P06-TS02] Check command runs as argv with no shell, honors the timeout, and maps exit 0, 1, other, and timeout to exists, gone, unknown, unknown
      As built: `tests/command_adapter.rs` against the real `SystemProcess` with stub scripts (shell metacharacters arrive literally and run nothing; the timeout kills the process group; output bounded; null stdin), plus the mapping in `core::cloud` and `mark-cleaned` in `service/cloud/tests.rs`
- [x] [P06-TS03] No hook code path can reach `CommandPort` (FR-CLOUD-7d)
      As built: structural, `tests/hook_no_commands.rs` (field-by-field destructuring of the hook's structs breaks the build if a port is added; a source scan of the hook-path modules; only `main` names `SystemProcess`); at run time, `tests/cli_cloud.rs` shows the session-start hook and refresh run no check command
- [x] [P06-TS04] `object clean` on a cloud object prints `delete_command` and executes nothing
      As built: the fake `CommandPort` records no call (`service/cloud/tests.rs`, `tests_cloud.rs`), and in `tests/cli_cloud.rs` neither the delete nor the check stub leaves its marker; status and action log unchanged
- [x] [P06-T01] Cloud registration flags (`--provider`, `--account`, `--region`, `--resource-type`, `--resource-id`, `--delete-command`, `--check-command`)
      As built: also `--check-timeout`; commands are JSON argv arrays (§12.1a); a new cloud object needs `--delete-command`; `object update` takes the command flags; `object view` shows them; store primitive `set_commands` in both stores (design §11)
- [x] [P06-T02] `cloud-gone` condition, `doctor` and `mark-cleaned` integration, `check-run` logging
      As built: `CommandPort` passed as `Checks::Run` to on-demand `blocker evaluate`, `doctor --fix` and `mark-cleaned` only; the session-start refresh and a report-only `doctor` run none; in-scope objects only, once per call; each run logged at once; `db import` drops check commands (design §11)
- [x] [P06-T03] Review round (independent review of PR #11: 6 medium, 12 low findings)
      As built: the printed delete command runs exactly the stored argv in sh, bash and zsh, and none is printed for an argument with a control or invisible character (F1); a check program must be an absolute path, a stored relative one never runs, and every `check-run` records `cwd` and `program` (F2); `object clean` and a line before each check run say who set the command, from the action log (F3, F4; limits of the human-only gate stated in design §11); SIGHUP is handled like SIGTERM (exit 129, `BROT903`), an interrupted run is logged once and aborts the operation (F5); the session-start test really starts a refresh (F6); lows F7–F10 and F15–F18 fixed with tests; F11 as designed, F12 documented; F13 and F14 deferred to P09. Round 2: no legitimate operation reads "not recorded" (contract case matrix, both stores), so a check command no action on this machine set (a direct database write, or one matching only an imported action) never runs and is logged as refused (F3); `-q` drops the pre-run notice in all three commands; command lines print only printable ASCII (F14 for command lines, N2, N3); an unattributed re-registration of an existing cloud object is accepted again (N6); a run never started writes no row (N7); an imported setter is reported as imported (N5), recognised by being older than the `import` action and not only by the machine ID inside the export file, which can be edited; a command named again with an unchanged value is logged when nothing on this machine recorded it, so a person can confirm a refused check command; the pseudo-terminal route stays a D-14 limit
- [x] Regression Test Status
      `make check`, `just all` (585 tests), `just test-slow` (4 tests, hook latency benchmark included) and `just msrv` pass

### Deliverable
```bash
$ brot object clean obj_12
obj_12 is a cloud resource; brot does not delete it. Run:
  gcloud run services delete api --project my-proj --region us-central1
set by: human at 2026-11-14T09:00:00.000Z
then: brot object mark-cleaned obj_12
```

### Automated Verification
- `just all` passes

### Manual Verification
- Register a real throwaway cloud resource with a check command, delete it by hand, and confirm `mark-cleaned` verifies it is gone. The check command must be a script (absolute path) that wraps the provider tool and exits 1 only when the resource is confirmed absent, never a raw `describe` call
- With the provider login expired (or the network off), run `brot doctor --fix` and confirm the live resource is not marked `gone`: the wrapper must exit something other than 0 or 1, so the result is `unknown`
