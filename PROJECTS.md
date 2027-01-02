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
- Check the impact on CLI help, examples, machine output, embedded skill topics and routing, companion plugin instructions and hooks. Update affected surfaces with the behavior, limits and reason for the recommended workflow. Record why unchanged surfaces need no update. Apply the same check to CI changes when they affect a documented workflow.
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
- [-] [P03-T09] Known limit, not carried into P05: revision 3 of the deletion design records no volume identity, so after a parent directory is deleted (for example `rm -rf` of a temp directory) the objects inside read as `unknown` and stay in their status until `brot object mark-cleaned <id>`. Telling a deleted directory from an unmounted volume needs a volume identity recorded at registration; a later project would have to record one.
- [x] Regression Test Status
      2026-11-15, review round 3 (P14-T12), on head `2c92a70`, macOS arm64: `make check`; `just all` (1161 tests run: 1161 passed, 139 skipped); `just msrv` (1.96); the Linux cross-check `lint-linux.sh`; and a fully green `just test-slow`, started at a load average of 9.7: `Summary [  39.875s] 139 tests run: 139 passed, 1161 skipped`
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

## [x] Project P04: Harness hooks (v0.4.0)
**Goal/Requirement**: Automatic, fail-open registration and session tracking through `brot hook <harness> <event>` for Claude Code, Codex, OpenCode, and Muse.
- Requirements: FR-OBJ-5d, 9, 9a; FR-SES-3 (links), 6; FR-HOOK-1, 2 (PID capture), 3, 4, 5a, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19; FR-STAT-6, 7.
- Design: §5, §10, §15.

**Out of Scope**
- Writing any harness config (FR-HOOK-17). The hook declarations themselves ship in T4.

### Tests & Tasks
- [>] [P04-TS01] Capture real payload fixtures for all four harnesses; Muse via `muse plugins hook test` (FR-HOOK-10, V4)
      Captured on 2026-11-14 into `tests/fixtures/hooks/` for Claude Code 2.1.325, Muse 1.4.20 and OpenCode 2.3.0, through throwaway settings; the owner's harness configuration was checksum-verified unchanged. Findings and 17 disagreements with design §10.3 are in `docs/research/p04-hook-payloads.md`. `muse plugins hook test` replays a fixture and captures nothing, so Muse was captured from a real headless run instead.
      Codex 0.169.0 captured 2026-11-18 (one `codex exec` run with `--dangerously-bypass-hook-trust`, owner-approved; owner config checksums unchanged) into `tests/fixtures/hooks/codex/`: `tool_response` carries no exit status and a failing `false` arrives as an ordinary `PostToolUse`, so the adapter now counts every Codex command as succeeded unless a non-zero `exit_code` is given (owner decision, option A); a replay of the capture registered the worktree and the branch (v0.8.2). Moved to P17 (owner decision 2026-11-23): Codex subagent and compaction events (still `codex/documented/`); the interactive-only events (`/clear`, compaction, resume, fork) for every harness except Claude Code's `/clear` and compaction. Commands are in the research note and in `tests/fixtures/hooks/codex/README.md`. Claude Code part done 2026-11-18 (owner run, Claude Code through a throwaway `--settings` file): the `PostToolUse` payload for `mkdir -p sub && cd sub && pwd` has the `cwd` from before the command, as the recognizer assumes; `/compact` produced `PreCompact`, `SessionStart` (`source: compact`) and `PostCompact` in the same session, and `/clear` produced `SessionEnd` then `SessionStart` (`source: clear`) with a new session ID; a `git worktree add ../wt2 -b fix2` registered the worktree and the branch through the hook. These payloads are not yet added to `tests/fixtures/hooks/`.
- [x] [P04-TS02] Adapter fixture tests: every fixture parses to the expected `HookEvent`; every output snapshot is harness-correct JSON (`insta`)
- [x] [P04-TS03] Recognizer table tests for every FR-OBJ-9 rule, including chained commands and the FR-OBJ-9a exclusion list
- [x] [P04-TS04] Fail-open tests: malformed JSON, unknown event (`pre-tool`), locked database, schema-behind database, injected panic all exit 0 and log to `hook.log`
- [x] [P04-TS05] Latency benchmark (`slow`): `post-tool-use` p95 < 100 ms, `session-end` < 1 s, over 200 runs (V1). Include a file registered in a directory with 10,000 entries: since v0.2.1 canonicalizing an existing final path component always reads the whole parent directory, whether or not its spelling matches (P07-T05; the v0.2.1 review measured 35 ms for 50,000 entries in a debug build)
      Measured 2026-11-14, debug build, macOS arm64, 200 runs each: file write in a 10,000-entry directory p95 18.1 ms; `git worktree add -b` p95 33.4 ms; a command with no candidate p95 5.0 ms; `session-end` p95 5.7 ms; `session-start` p95 8.0 ms. Not measured on Linux.
- [x] [P04-TS06] Same-process `continues` rule: links on matching PID and start time; no link when either is missing; the harness PID resolves through an intermediate shell or stays NULL (V2, V8)
- [x] [P04-TS07] Session-start FYI lists only scope objects and blockers cleared since `last_fyi_at` (FR-STAT-7)
- [x] [P04-T01] `brot hook` entry point, event model, and the four adapters
      As built: the event model and adapters are in `crates/core/src/hook/`; each adapter is a pure function from the event name, the payload and a one-variable view of the environment. The entry point always exits 0, prints nothing on stderr, logs to `hook.log`, never migrates or creates the database, and records every event in `hook_events`. The Codex adapter follows the 2026-11-18 capture (`tests/fixtures/hooks/codex/`) for session and `Bash` events, and Codex's documentation for subagents and compaction (`tests/fixtures/hooks/codex/documented/`). The OpenCode plugin contract (event names and the `{"context": …}` output) is defined in design §10.3 for T4 to adopt.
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
      Known limits: when a failing command is masked (for example `… 2>&1 | tail`) and the line exits 0, an object that already existed can be registered (it needs validation, like every hook registration); Claude Code reports the directory before a command (P04-TS01, captured 2026-11-18). (Table output of stored values is stripped of terminal control characters since v0.4.1, P08-T04.)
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
      Done 2026-11-22/23 with plugin v0.1.0 and brot 0.8.2/0.8.3: Codex 0.171.0 (installed from the marketplace, one `codex exec` with `--dangerously-bypass-hook-trust`), Muse 1.4.25 (installed and approved; a subagent was linked through `MUSE_SESSION_ID`), OpenCode 2.3.0 (module symlinked; `opencode run --standalone`), and Claude Code 2.1.330 (one headless session with `--plugin-dir`). Each registered the worktree and its branch as hook registrations; `brot doctor` 0.8.3 shows Codex, Muse and OpenCode declared and firing.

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

## [x] Project P05: Safe delete for local and git-remote types (v0.5.0)
**Goal/Requirement**: The full sanity-pass and clean pipeline for files, directories, worktrees, local branches and PRs, with quarantine, trash, and hard modes. For a remote branch, `object clean` prints the leased push for a person to run.
- Requirements: FR-OBJ-4c, 7c; FR-DEL-1 to FR-DEL-14 (including 3a); NFR-2 (git-remote cleanup). Two parts are deferred by the owner's decision of 2026-11-14 and are departures in design §9.7: the cross-volume copy of FR-DEL-14 (project P10) and the delete of a remote branch of FR-DEL-7 (project P11).
- Design: §2 (status rules), §3.2 (migration 4), §6.2, §6.3, §8.3 (recovery by phase markers, `--assume-lost`), §9 (with the §9.0 threat model and owner decisions), §12 (`--assume-lost`, `quarantine purge <id>`), §13 (deny list, mounts, modes, quarantine areas, project-config limits), §14 (`BROT509`), §18 (V10, V12, V13, V16).
- A file or directory is quarantined, trashed or hard-deleted. A quarantine is one exclusive rename on the item's own volume: into the central area when the item is on that volume, and otherwise into an area beside the item, where it stays held. Nothing is copied.
- A worktree is deleted with `git worktree remove` after the checks and is never quarantined. Files git ignores are deleted with it (owner decision, 2026-11-14).
- A local branch is deleted with a backup ref. A PR is closed. A remote branch is not deleted by brot: `object clean` runs nothing, prints the leased push, and asks for `brot object mark-cleaned <id>` afterwards, as for a cloud object.

**Out of Scope**
- Cloud deletion (OOS-4); worktree archive mode and a stored cleanup policy (T4 C-2, C-4; see design §15).
- The cross-volume copy into the central area, FR-DEL-14's "copy, then verify, then delete": deferred to project P10. An item on another volume stays quarantined beside its original.
- brot deleting a remote branch itself (FR-DEL-7), with the fetch, the backup ref and the leased push: deferred to project P11.
- Cleaning a hand-deleted worktree whose administrative entry holds submodule repositories: deferred to project P12. brot refuses such an entry and names the git command that drops it.
- A volume identity recorded at registration (P03-T09): the design records none, so an object under a deleted parent directory reads as `unknown` until `brot object mark-cleaned <id>`.

### Tests & Tasks
- [x] [P05-T00] Gate, run before any other P05 task: two independent reviews of design §9 must report no open blocker inside the threat model. Closed on 2026-11-14 by the owner's rule for the last confirmation pass: each part a reviewer did not confirm was deferred (projects P10, P11, P12) and P05 code starts on what remains.
      - Round 1 (2026-11-14, against `7a4646d`) **blocked**: Codex 13 blockers, 5 majors, 1 minor; second reviewer 9 blockers, 4 majors, 12 minors (`docs/reviews/2026-11-14-s9-codex.md`, `-s9-claude.md`, triage `-s9-triage.md`).
      - Round 2 (2026-11-14, against `43a8531`) **blocked**: Codex 11 blockers, 3 majors, 3 minors; second reviewer 4 blockers, 12 majors, 15 minors (`-s9-codex-round2.md`, `-s9-claude-round2.md`, triage `-s9-triage-round2.md`).
      - Round 3 (2026-11-14, against `be857af`, with the threat model stated) **blocked**: Codex 8 blockers, 2 majors, 1 minor group; second reviewer 6 blockers, 7 majors, 11 minors. Seven of Codex's eight blockers were in mechanisms that revision 2 had added.
      - Owner decisions, 2026-11-14 (design §9.0; final, and not review findings): the threat model; a worktree is deleted, not quarantined, and ignored files go with it; a cross-volume quarantine is copy, verify, delete (FR-DEL-14 as written); an override clears only named refusals, eight keys are never overridable, and only `--force-agent` needs `--reason`; every quarantined item has a record file beside it. The automatic endings below narrowed two of these: the copy is deferred, and seven of the eight keys remain.
      - Revision 3 of the design (branch `docs/p05-s9-design-fixes`) applies those decisions and removes the round-2 mechanisms. `docs/reviews/2026-11-14-s9-resolution.md` maps every finding of rounds 1 to 3 to its disposition.
      - Round 4 (2026-11-14, against `915b66c`) **blocked**: Codex 2 blockers; second reviewer 1 blocker, 4 majors, 14 minors. No blocker was found by both reviewers, and both confirmed the blockers of the earlier rounds resolved. It was the last full round.
      - The owner chose "fix and confirm" on 2026-11-14. The three blockers, the four majors, the minors and the macOS `com.apple.provenance` issue are fixed in the text; `docs/reviews/2026-11-14-s9-resolution.md` maps each one. The confirmation is each reviewer checking only the fixes to its own findings. It is not a review round.
      - Pass rule for round 4. Each reviewer labels every finding with a severity, a component (rename core, cross-volume copy, worktree removal, branch and remote branch, recovery, other) and whether it is inside the threat model. Pass means zero blockers inside the threat model from both reviewers. If the only blockers are in worktree removal or in branch and remote-branch cleaning, P05 is narrowed to files and folders. A blocker in the rename core, the copy stage or recovery goes back to the owner. A blocker labelled `other` goes back to the owner too. On a pass, the author fixes the majors, and each reviewer is asked to confirm only the fixes to its own findings; that is not a further review round.
      - First confirmation pass (2026-11-14, against `ef951a2`) **not all closed**. The second reviewer closed 19 of its 20 items. Codex closed both of its original findings. Three of the fixes had a hole in them, one per mechanism: the rule for fresh entries in the copy stage assumed a clock that nothing enforced (Codex); the one git rule looked for signs of a partial clone and missed a filtered clone whose configuration had been removed (Codex); the stale-entry plan of worktree removal did not read the submodule repositories under the administrative entry (second reviewer). The second reviewer also raised seven minor points. Reports: `docs/reviews/2026-11-14-s9-codex-round4-confirm.md`, `-s9-claude-round4-confirm.md`.
      - The owner chose, on 2026-11-14, one more fix-and-confirm pass with automatic endings: if the copy stage is still not confirmed after this pass it is deferred to a later project; if a git fix is not confirmed, the git cleanup it protects is deferred; P05 code starts after this pass in every case.
      - The owner accepted one loss in the copy stage on 2026-11-14, with these words: a write by a program that still holds a file open, landing between brot's last comparison of that entry and its deletion (design §9.6).
      - The second fix pass makes each of the three rules fail closed: it checks the property directly, or allows only what is known good and refuses the rest. The copy stage runs only on a named list of file systems (today `apfs`) and stops when the clock moves backward. The git rule walks the whole history of the commits it backs up. The stale-entry plan gives everything under the administrative entry one disposition. `docs/reviews/2026-11-14-s9-round4-fixes-2.md` lists what changed for each reviewer, and the resolution map has a section for the confirmation findings.
      - P05-T01 starts after the second confirmation pass in every case, by the owner's choice above: with every fix confirmed, with the copy stage deferred to a later project, or with a git cleanup deferred. The owner approved the three other departures in design §9.7 (FR-DEL-3a, and FR-DEL-7's ref name and push command) on 2026-11-14.
      - Second confirmation pass (2026-11-14, against `da7c3fc`) **not confirmed**. Codex confirmed neither of its items and reproduced three sequences. Copy stage: a write through a memory mapping leaves the file's times unchanged, so every comparison passes and the older copy replaces the newer source. Copy stage: a timestamp-preserving write to a later name of a hard-link group passes the reduced comparison made before that name is unlinked. Repository completeness: a repository whose `objects` directory is a symbolic link to another repository's passes all four tests, and the other repository's garbage collection then removes what the backup ref points at (shown with a remote-branch delete). The second reviewer closed everything it had raised and did not confirm the stale-entry table as a whole: a paused operation inside a submodule repository under the entry (a rebase with an autostash) is deleted with no refusal. Reports: `docs/reviews/2026-11-14-s9-codex-round4-confirm-2.md`, `-s9-claude-round4-confirm-2.md`.
      - The automatic endings were applied, and nothing was fixed again. The cross-volume copy is deferred to project P10. The delete of a remote branch, which is the git cleanup that the completeness fix protected, is deferred to project P11. Cleaning a stale worktree entry whose `modules/` directory is not empty is deferred to project P12. Seven keys are never overridable: the eighth, `remote-url`, existed only for the remote-branch delete. The design text of the deferred parts is at commit `da7c3fc`.
      - P05 code starts. In scope: quarantine by one rename on the item's own volume (the central area, or an area beside the item), restore, purge, `hard` and `trash`; worktree removal, including a stale entry that holds no submodule repositories; local-branch deletion with a backup ref; closing a PR; for a remote branch, the printed leased push.
- [~] [P05-TS01] `assert_object_type_contract` (C1–C9) for every built-in type against recording fakes
      Not covered: the fake-level suite does not clear `unmerged` or `escaping-symlink` (tested elsewhere), and checks which refs, directories and `branch.<name>` change only on real git (`tests/contract_real_git.rs`, `tests/clean_branch.rs`). Contract case C6 runs through the binary for every type (`tests/p05_e2e.rs`; `cloud` since P14, `tests/cli_cloud.rs`).
      - C4, renames: only the two of design §6.3 C4 happen (capture, move back); any other rename fails the test, and nothing is copied
      - C4, removals and creations: only those C4 lists; the root itself is removed only by `trash`
      - C4, git: only the planned refs (the backup refs, the local branch), the worktree's directory and administrative entry, and `branch.<name>` change; the recording `GitCli` sees no `fetch` and no `push` for any type
      - C7: each type's postcondition holds, with open, closed and merged PR fixtures (a closed PR still `locate`s as existing); a remote branch's `PrintCommand` plan changes nothing
      - C9: on every fixture whose `check` passes, `execute` succeeds
      - C9: for every overridable refusal key, `execute` with the effect variant that key selects succeeds; a dirty tree and a submodule are removed with one `--force`; `submodule-unpushed-commits` selects none and is cleared together with `submodules`; in the stale-entry plan no key selects `--force`, `dirty-tree` is cleared alone, and `submodules` cannot be cleared
- [~] [P05-TS02] The same contract suite against real `SystemFs`/`GitCli` in temporary repos (`slow`)
      Missing: type `pr` has no real-adapter run (its cases use a stub `gh`; no test reaches GitHub). The branch run compares refs and the config section, not the file tree.
      - C9 fixtures: a dirty tree, a submodule, a stale entry with staged changes in its index, a stale entry whose `modules/` directory is not empty (refused), a locked worktree (refused), a branch pushed without an upstream and not merged into HEAD
      - `git for-each-ref` and the file tree, compared before and after, differ only by the plan's footprint
- [x] [P05-TS03] Sanity pass and deny list (steps 6b–6d)
      As built: the Linux bind-mount line runs on Linux CI only (`tests/clean_mounts_linux.rs`, inside `unshare -Urm`). A deny entry with a human `--force` at a TTY is asserted at the override gate, not through the binary.
      - an escaping symlink refuses a recursive delete with `BROT506:escaping-symlink`
      - each of these refuses with `BROT505`, even with `--force`, `--force-agent` and any `--override`: `/`, `$HOME`, a primary repo root, a path inside a primary repo's `.git` (including a root of `<repo>/.git` itself), the data dir, the database moved by `BROT_DB` with its `-wal`/`-shm` files, `<db-dir>/quarantine/`, the user config dir, a system config file, the `BROT_CONFIG` file, a project `.brot/` directory, a `.brot-quarantine-<uid>/` directory, and every default prefix
      - a deny entry reached through a symlink matches in its fully resolved form: `/etc` against `/private/etc` on macOS, a symlinked `~/.ssh`, a `deny.paths` entry whose final component is a symlink
      - a root that is a mount point, and a tree with a mounted descendant, refuse with `BROT505`, and the walk does not descend
      - on Linux inside `unshare -Urm`, a same-device bind mount under the root refuses with `BROT505`, for a directory and for a single file, and so does a root that is a bind-mount point (V12)
      - an unreadable mount table refuses a recursive effect with `BROT505`
      - a `directory` object that is itself a linked worktree (a row written before P05), a linked worktree contained in a `directory` plan, and one nested below the root of a `worktree` plan (under an ignored `.claude/worktrees/`) each refuse with `BROT505`
      - a submodule below a root is not a linked worktree for the deny rule (its git directory holds no `commondir`)
      - a linked worktree registered as `worktree` is not a repo root
      - `deny.unprotect` in user config removes one exact entry, and unprotecting a primary repository root lets a clean of that root through, including the paths inside its git directory
      - `deny.unprotect` in project config is rejected with `BROT203`
      - the quarantine destination of a default-mode clean does not trip the deny list
- [x] [P05-TS04] Fresh status (stage 2)
      As built: most lines run against the fakes (`crates/core/src/service/clean_fresh/tests.rs`); the stale status, the parent symlink, the returned `gone` worktree and the stage-1 refusals also run through the binary. A missing parent refuses with `BROT502` for every type except `custom`, `cloud` and `pr` (design §9.1 "As built (P05)").
      - a stale stored status refuses with `BROT502` and is corrected, with an `update` action whose `detail.source` is `clean-stage-2` (FR-OBJ-4c)
      - a stored `ready` worktree that became dirty is corrected to `active` and refused with `BROT502`; the next clean refuses with `BROT504:dirty-tree`
      - a stored `active` object whose checks pass is not refused at stage 2
      - a `satisfied` blocker whose condition is false again is reopened and refuses
      - a parent directory replaced by a symlink refuses with `BROT509` (locator form) and writes nothing
      - a `git remote set-url` since registration refuses a remote branch at step 2a with `BROT509`
      - a missing parent directory (unmounted volume) refuses with `BROT502` and writes nothing
      - `needs_validation`, open blockers and `keep` refuse with `BROT503`
      - `quarantined`, `cleaned` and `gone` inputs refuse with `BROT503` at stage 1
      - a stored `gone` worktree whose directory is back is corrected to `active` with `needs_validation`, refused with `BROT502`, and its directory is untouched
- [~] [P05-TS05] Quarantine by rename, the record, restore and purge on one volume
      Missing: a real Linux bind mount inside a held item (fakes only); a test that the dry-run plan names the beside-item area. Extended attributes and resource forks are tested on macOS only.
      - a same-volume item goes to `<db-dir>/quarantine/<machine_id>/<obj-id>/<n>/item/<basename>`, with `<n>` equal to the row ID, and nothing is copied
      - `record.json` is written and flushed before the capture rename: a kill before the rename leaves an attempt directory with the record and no item
      - the two directories the capture rename changed are flushed before `verified_at` is committed
      - `record.json` holds the format version, object ID and type, original path, capture time, brot version, machine ID, area ID, attempt token and restore command
      - editing `record.json` changes nothing brot does, apart from the identity check: the database is authoritative
      - the captured item keeps its inode, symlinks (target text), empty directories, extended attributes and, on macOS, resource forks
      - an attempt directory that already exists, a quarantine-path component that is a symlink or owned by another user, and a `<machine_id>/` with entries and no `area.json` each refuse with `BROT509`
      - two databases (`BROT_DB`) with colliding object and row IDs quarantine into separate `<machine_id>/` directories, and a `hard` clean or purge in one never deletes the other's held item
      - two users cleaning in one shared directory use different `.brot-quarantine-<uid>/` areas
      - an `EXDEV` rename into the central area moves nothing and the capture is repeated in the beside-item area
      - an item on another volume than the central area (a second volume: a disk image on macOS, a tmpfs on Linux) is captured into `<parent>/.brot-quarantine-<uid>/<machine_id>/<obj-id>/<n>/item/<basename>` on its own volume and stays `held` there: nothing is copied, nothing appears in the central area, and the plan, the result of the clean and `quarantine list` name the beside-item area
      - restore, purge, `hard`, the identity check and recovery behave in a beside-item area as in the central area
      - a same-volume restore is one exclusive rename
      - restore refuses an occupied path with `BROT507`, including an occupant created after the last check and a dangling symlink, and the occupant survives byte-identical
      - restore refuses a missing parent with `BROT507`
      - restore refuses with `BROT509`, writes no `restore_started_at` and leaves the row `held` when the original path's parent is on another volume than the item (a `FakeFs` with another `st_dev` there); the message names the item path and both volumes. An `EXDEV` from the restore rename refuses with `BROT509` and clears the marker
      - restore refuses with `BROT509`, and writes no `restore_started_at`, when the item is not in its attempt directory; an item that vanishes between that check and the rename (`ENOENT`) refuses with `BROT509` and the marker is cleared
      - restore refuses with `BROT508` when its original path lies under the roots of a `cleaning` object, and a claim refuses with `BROT508` when a started restore's original path lies under its roots
      - restore and purge change nothing and report `BROT509` when the identity check fails: the volume is unmounted, another disk is mounted at the same path, or `record.json` holds another token
      - purge honors retention, writes `destroy_started_at` before the first deletion, and deletes the payload, then the record, then the directories
      - purge and `hard` delete only the recorded payload; a stray co-resident file is left in place and reported
      - `hard` and purge fully delete an item that holds a mode-0500 directory with children, a user-immutable (`uchg`) file and a `uchg` directory: brot adds owner write and search permission with `fchmod` and clears the flags first (design §9.5 "Deleting inside an attempt directory"). The flag cases run on macOS only: Linux has no user flags
      - a `uchg` file that also has a link outside the item keeps its flag: the deletion stops, the row stays `held`, the remainder is reported, and the outside file is unchanged
      - a blocker brot never relaxes: a system-immutable flag cannot be set without privileges on macOS or Linux, so this case is not testable on a real filesystem; the fault-injecting `FakeFs` returns `EPERM` from `unlinkat` in its place, and the row stays `held` with the remainder reported
      - a same-device bind mount inside a held item stops the purge with `BROT505`, and nothing under the bind source is unlinked (Linux)
      - purge sets the object `cleaned` unless a registration arrived after `moved_at` (then §3.4 revival, with `needs_validation` for a hook registration); a re-created path with no new registration stays `cleaned`
      - `quarantine purge <id>` purges one held item regardless of age, and refuses an ID with no `held` row (`BROT301`) or a locked one (`BROT508`)
      - a row with `destroy_started_at` is finished by the next purge without waiting for the window, and restore refuses it with `BROT509`
      - purge never acts on a `pending` row
      - restore and purge of the same item run concurrently: exactly one wins and the other refuses with `BROT508`
      - restore and purge remove the emptied `<n>/`, `<obj-id>/`, `<machine_id>/` (with its `area.json`) and `.brot-quarantine-<uid>/`, after which the parent directory can be cleaned
      - a process holding a file open that writes after the capture writes into the quarantined item (the §9.6 limit, asserted so a change is visible)
      - a project `delete.quarantine-retention` is rejected with `BROT203`
- [-] [P05-TS06] Remote branch against a local bare remote. Retired: brot deleting a remote branch is deferred to project P11 (design §9.7). The lines of this test are at commit `da7c3fc`. Its lines for the completeness rule moved to P05-TS17, and what P05 does for a remote branch is P05-TS30
- [~] [P05-TS07] Override gate (§9.2)
      Missing: the `jsonl` form of the modified-file list; a human `--force` at a TTY through the binary (asserted at the gate).
      - `--force` without a TTY, or from a non-human caller, exits 4 with `BROT402`
      - `--force-agent` without `--reason` exits 2 with `BROT201`
      - a human `--force` without `--reason` is not prompted and proceeds; its `override` action has an empty reason
      - `--override` without `--force`/`--force-agent`, and `--force` without `--override`, are `BROT201`
      - each of the seven never-overridable keys given to `--override` is `BROT201`: `locked`, `hidden-changes`, `unborn-head`, `operation-in-progress`, `checked-out`, `symbolic-ref`, `partial-clone`
      - a worktree with an escaping symlink and a dirty tree, overridden with only `BROT506:escaping-symlink`, still refuses with `BROT504:dirty-tree`, and the fake git records no `--force`
      - `--force` reaches `git worktree remove` only for a cleared `dirty-tree` or `submodules`, and exactly once
      - clearing `unpushed-commits`, `unmerged` or `escaping-symlink` selects no `--force`
      - under a cleared `dirty-tree`, the plan lists the modified and untracked files that will be deleted, in the dry run and in the real run, in `table`, `json` and `jsonl`
      - the `override` action records session, trust level, reason, every cleared key and the selected effect variant
      - a released attempt keeps its `override` action, and `object list` shows `! overridden` while any `override` action exists
- [~] [P05-TS08] `--dry-run` is read-only (C5, §9.3)
      Missing: `not evaluated` and no `check-run` action (no check command exists before P06); a dry run of a real partial clone (the branch `check` is tested); a dry run that shows the beside-item area.
      - its output equals the executed plan, except that the quarantine `<n>` is printed as a placeholder
      - with a stale stored status, with `--force-agent --override …`, with an unknown calling session, with a pending migration (`BROT501`, no backup written), and at a TTY without `--yes` (no prompt, no `BROT205`), these are unchanged afterwards: the logical database content (every table, compared by query), the backups directory, `hook.log`, every git ref, and the worktree index file; no `FETCH_HEAD` exists
      - SQLite's own `-wal` and `-shm` sidecar files may appear on the read-only open and are not counted
      - with no database file at all, every ID is `BROT301` and no file or directory is created
      - no `check-run` action is written, and check-command blockers print `not evaluated`
      - every git call carries `GIT_OPTIONAL_LOCKS=0`, and no `git fetch` runs
      - in a partial clone with promised objects missing, a dry run fetches nothing: every local git call carries `GIT_NO_LAZY_FETCH=1`, checked through the child environment and the object store
      - for a worktree the dry run lists the files git ignores; for an item on another volume it shows the beside-item area as the place where the item will be held
- [x] [P05-TS09] Claim race and `cleaning` guard
      As built: no registration from `brot hook` carries a blocker, so the hook form of `--blocked-by-*` cannot occur. Both restore refusals name `brot doctor --fix --object <id>`. The claim-group lines run against the fakes.
      - a blocker added after stage 3 makes step 10a refuse with `BROT508`
      - an object registered under the roots between step 6e and step 10a makes the claim refuse with `BROT508` (set comparison)
      - each of these refuses with `BROT508` against a `cleaning` object: `blocker add`, `object validate`, `object validate --keep`, `object update --status keep|active`, `object mark-cleaned`, `object restore` while the lock is held (the lock-free cases are the line after next), `object register` (with and without `--blocked-by-*`), a registration of a new path inside the object's roots, and a second `object clean`
      - the same registrations through `brot hook` record nothing, log to `hook.log` with `outcome=error`, and exit 0
      - `object restore` on a crashed clean (lock free): a `pending` row without `destroy_started_at` whose item is in its attempt directory is moved back and the claim released; a `pending` row with `destroy_started_at` refuses with `BROT509`, and `doctor --fix` then finishes the deletion; a `cleaning` object with no `pending` row, or whose item is not in its attempt directory, refuses with `BROT508`; both refusals name `doctor --fix`
      - a same-path object that joined the claim group is `cleaning`: `object validate --keep` and `blocker add` on it refuse with `BROT508` after the claim
      - step 10d marks every other member of the claim group `cleaned` with the reason `cleaned with obj_<id>`; a release returns each member to its own prior status
- [x] [P05-TS10] Crash recovery by recorded phase (§8.3): kill the process at every marker boundary; `doctor --fix` reaches the table's row in each case and loses no data
      As built: every row runs through the binary (`tests/p05_crash.rs`), except a kill between a capture and its verification after a replaced file (one checkpoint per run cannot place it; tested against the fakes). "Evidence unavailable" is made by rewriting `area.json`, not by unmounting a volume. `trash` rows run on macOS only.
      - `pending` row without `capture_started_at`: released, row `abandoned`, whatever exists at either path, including when no quarantine area was ever created on a second volume
      - killed after the capture rename, before `verified_at`: the item is moved back and the claim released; `quarantine purge` never touches the row
      - the same with a file replaced after step 10b: the replacement is moved back, never purged
      - a move back that cannot run (original occupied; parent removed): the row stays `pending`, both paths are reported, and `object restore` (once the path is usable) or `--assume-lost` ends it
      - `verified_at` without step 10d: row `held`, object `quarantined`
      - `hard` killed after `destroy_started_at`: the deletion is finished, row `purged`, object `cleaned`; this also holds when another file was created at the original path meanwhile, and that file is not revived into the old object
      - a `hard` remainder whose deletion fails again: row `held`, object `quarantined`
      - worktree, killed before `effect_started_at`: released
      - worktree, killed after `effect_started_at`, git finished: `cleaned`
      - worktree, killed after `effect_started_at` with the `git worktree remove` child paused: not released; guarded writes refuse with `BROT508`; after the child finishes, the next `--fix` ends it as `cleaned`
      - worktree, killed after `effect_started_at`, git refused: it stays `cleaning` and reported until `--assume-lost`
      - `trash`: no marker, released; marker and path gone, `cleaned`; marker and path present, `active` with `needs_validation`
      - local branch: the backup ref exists, `cleaned`, also when the branch name was created again; no backup ref, released
      - a local-branch claim, and a worktree claim with `effect_started_at`, whose repository directory is missing or unreadable: `doctor --fix` reports it and changes nothing; it recovers the claim after the repository returns, and `--assume-lost` ends it otherwise; a worktree claim without the marker is released even then
      - restore killed after its same-volume rename: row `restored`, object `active`; killed before it: marker cleared, row `held`
      - purge killed mid-deletion, and purge killed after the record was removed but before its directory was: finished, row `purged`
      - a `held` row whose item is missing with no marker: reported, unchanged, never `active`; `--assume-lost` ends it
      - evidence unavailable (the volume unmounted; another disk at the same mount point): reported, unchanged; recovered after the right volume returns
      - claim row missing with `pending` row present, `pending` row missing with claim present, and both missing each reach their own row of the missing-rows table
      - after each released recovery, a second `object clean` is not `BROT508`
      - a crash after a restore or purge commits, before its directory removals: the next `doctor --fix` removes the emptied directories and the parent can be cleaned
- [~] [P05-TS11] Worktree checks (§6.2)
      Missing: the `jsonl` form of the ignored-file list; the table form is asserted for the dry run only.
      - with `status.showUntrackedFiles=no` set, an untracked file still refuses with `BROT504:dirty-tree`
      - a locked worktree refuses with `BROT504:locked`, and no override passes `--force` twice
      - an initialized submodule refuses with `BROT504:submodules`
      - an initialized submodule with a commit on no remote-tracking branch (the superproject clean and pushed) raises `BROT504:submodule-unpushed-commits` beside `submodules`, at stage 4 and again in the step-10b repeat; the plan lists the commit; with only `submodules` named the clean still refuses; with both keys named the worktree is removed; a submodule whose commits are all on a remote-tracking branch raises only `submodules`; a commit that the remote holds only under a tag is listed too
      - a `skip-worktree` path that exists on disk and an `assume-unchanged` entry refuse with `BROT504:hidden-changes`; a sparse checkout whose `skip-worktree` paths are absent passes
      - an unborn HEAD refuses with `BROT504:unborn-head` (not a pass from empty `rev-list` output)
      - a worktree paused in `git rebase -i --autostash` (stopped at `break`), and worktrees with `MERGE_HEAD`, `CHERRY_PICK_HEAD`, `REVERT_HEAD`, `BISECT_LOG`, `sequencer/` or `MERGE_AUTOSTASH`, refuse with `BROT504:operation-in-progress` (not overridable), and the autostash commit still resolves
      - a partial-clone repository refuses with `BROT504:partial-clone`
      - a worktree of a depth-1 clone, and a worktree of a `git clone --shared` clone, each refuse with `BROT504:partial-clone` before any backup ref is written or anything is removed
      - the direct check (design §6.2), on real git (`slow`): a worktree of the fixture of P05-TS17 (a filtered clone with its remote removed and added again) whose HEAD is at `topic` refuses with `BROT504:partial-clone` before any backup ref is written; so does a worktree whose HEAD has a complete history while a private ref (`refs/worktree/saved`) points at a commit with a missing blob; the same fixture with a replace ref for the tip still refuses; a repository with an `info/grafts` file refuses; a repository whose `objects` directory is a symbolic link refuses; a private ref that points at a tag, a tree or a blob is walked without an error
      - an ignored `.env` and an ignored `build/` raise no refusal; the plan lists them in the dry run and in the real run, in `table`, `json` and `jsonl`; they are deleted with the worktree
      - commits on no remote-tracking ref refuse with `BROT504:unpushed-commits`; with that override the worktree is removed without `--force`, and its branch still has the commits
      - a detached HEAD whose commit is only on a stale `origin/topic` passes the check, and its HEAD is pinned under the backup ref, which still resolves after `git fetch --prune` and `git gc --prune=now`
      - a private ref `refs/worktree/saved` at a commit on no other ref: after the clean and `git gc --prune=now`, the commit resolves from `refs/brot/backup/<obj-id>/<k>.private/worktree/saved`
      - no other worktree's metadata changes
- [~] [P05-TS12] Contained and overlapping objects (step 6e, step 10a)
      Missing: the contained-child refusal run with `--force-agent` and every `--override`; the `deny.unprotect` and bare-repository-root variants of the repository-under-root line; a dirty registered worktree as the child.
      - a directory containing a registered `keep` child, a child with an open blocker, a `needs_validation` child, a `quarantined` child whose item lies inside the roots, and a registered dirty worktree each refuses with `BROT503` naming the child, even with `--force-agent` and every `--override`
      - a child that is `cleaned` or `gone` does not refuse; a `gone` child whose path exists again refuses with `BROT503`
      - a child in `cleaning` refuses with `BROT508`
      - a `quarantined` child whose item lies outside the roots passes while its original path is absent and nothing newer than `moved_at` is recorded on it
      - that child, re-created and registered again with a blocker, refuses with `BROT503`; when that happens between step 6e and step 10a, the claim refuses with `BROT508`
      - a registered `keep` worktree located elsewhere, whose repository lies under the root, refuses with `BROT503`, for a root unprotected with `deny.unprotect` and for a bare repository root
      - a registered branch whose repository lies under the root refuses with `BROT503`
      - a `keep` child registered under another spelling (`/private/tmp/Job/out.csv` before `/private/tmp/job` existed, case-insensitive volume) is found by `(st_dev, st_ino)` and refuses with `BROT503`
      - an object of another type at the same path (rows written before P05) passes when it is not `keep`, `quarantined`, blocked or `needs_validation`, and ends `cleaned`; one that is `keep` or `quarantined` refuses with `BROT503`
      - two concurrent cleans of a parent and its child let exactly one claim succeed and the other refuse with `BROT508`
      - from P05, registering a directory as `file`, a file as `directory`, or a linked worktree as `directory` is `BROT201`; a path that does not exist yet is accepted
- [x] [P05-TS13] Capture, then verify (steps 10b–10c) with a fault-injecting `FakeFs` and on real `SystemFs`
      As built: every line runs against the fault-injecting `FakeFs`; on the real file system only the swapped entry is tested (`tests/contract_real_path.rs`).
      - a path modified, added, removed or replaced after step 6a refuses with `BROT509`, releases, restores the prior status and calls no effect
      - an ancestor replaced by a symlink after step 10b is caught by capture step 1 (the parent's identity) before anything moves, and refuses with `BROT509`
      - an entry swapped between step 10b and the capture is caught after the capture, moved back by exclusive rename, and refuses with `BROT509`
      - the root entry's ctime, changed by the capture rename, does not fail verification for a `file` or a `directory` object; a changed ctime of a descendant does
      - an I/O error injected during the post-capture re-walk moves the item back before releasing (never `abandoned` with the item moved)
      - when the move back fails because the original path is occupied again, nothing is deleted: the row stays `pending` without `verified_at`, the object stays `cleaning`, and no later purge deletes the item
      - `hard` deletes from the item path in the quarantine area only, so a path swapped at the original location after verification survives
- [~] [P05-TS14] Release path and signals
      Missing: an injected I/O error (not a signal) in the middle of a `hard` deletion. The step-10d refusal and its §8.3 missing-rows row are tested in separate tests.
      - each effect failure before its point of no return (`BROT101`, `BROT102`, `BROT103`, `BROT401`) restores the prior status, deletes the claim rows, marks a `pending` row `abandoned`, and appends a `clean` action with `outcome` `released`; a second clean is not `BROT508`
      - SIGINT and SIGTERM before a point of no return release and exit 130 / 143; after one they finish step 10d and exit 130 / 143
      - an error or signal mid-`hard`-deletion ends the claim as `quarantined` with the row `held` and its `destroy_started_at` kept; `object restore` then refuses with `BROT509` and the next purge finishes it
      - a commit that fails at step 10d or at a release (a busy database, injected) stops the command with the error's code; the state equals the one a kill at that point leaves, and `doctor --fix` recovers it
      - a phase marker that cannot be committed leaves its step unrun and takes that step's own failure path: a release for `capture_started_at` and `effect_started_at`; `held` + `quarantined` for `destroy_started_at`
      - step 10d refuses with `BROT508` when its claim row or `pending` row is missing; removing only the `pending` row, only the claim row, and both are three cases, each asserted against its own row of the §8.3 missing-rows table
      - `git worktree remove` exits non-zero and git still lists the worktree: released with `BROT103`, nothing deleted
      - `git worktree remove` exits non-zero after dropping the administrative entry (a file inside a mode-0500 directory): the object is `cleaned`, the `clean` action names the directory left over, and the command exits with `BROT103`
- [~] [P05-TS15] Per-object lock
      Missing: a real `core.fsmonitor=true` and credential-cache-helper repository with a no-daemon check (the runner's `-c core.fsmonitor=false` and the lock descriptor are tested); the area-marker case across two real processes (tested in one process with a checkpoint).
      - with a clean paused between steps 10a and 10c (a test hook in the fake), `doctor --fix`, `object restore`, `quarantine purge` and a second `object clean` change nothing: doctor reports a live operation, the others refuse with `BROT508` or skip and report
      - after the paused process is killed, the OS frees the lock and `doctor --fix` recovers
      - two processes with the same `BROT_DB` and different `XDG_DATA_HOME` take the same lock file `<db-dir>/locks/obj_<id>.lock` and use the same central quarantine area
      - area markers, two processes: one process is held (a test hook) between creating a `<machine_id>/` and committing its row's `area_id`; a second process's sweep does not unlink `area.json` or remove `<machine_id>/`; when the first finishes, its captured item passes the identity check and a later capture in that area succeeds
      - a `brot hook` process takes neither `areas.lock` nor an object lock
      - a database opened through a symlink and by its real path uses one lock directory and one central quarantine area (`<db-dir>` comes from the resolved path)
      - no git child holds the lock: with `core.fsmonitor=true` and a credential-cache helper configured, the lock is free as soon as brot exits, and no brot git call started a daemon
      - a `git` or `gh` call that exceeds its time limit is killed with its whole process group and reaped before the claim is released
      - a claim group is recovered through its leader: `doctor --fix` changes no member while the leader's lock is held
- [x] [P05-TS16] Status-by-command table: one table-driven test per cell of design §9.4, for every command and every stored status, asserting the result or the exact code, and that a refusal changes nothing; the `object restore` cell for `cleaning` has four cases (lock held; `pending` row without `destroy_started_at`; with it; every other case)
      As built: `tests/p05_status_table.rs`, through the binary, one test per row of design §9.4.
- [~] [P05-TS17] Local branch
      Missing: a blob removed between stage 4 and the step-10b repeat; a full clean and a dry run of the filtered-clone fixture for a local branch (the check is tested); a recording `FsPort` for the symbolic-link test (the refusal is tested on real git).
      - brot plans at commit A, another process advances the branch to B before the `update-ref` transaction: the transaction fails, creates no backup ref, deletes nothing, and refuses with `BROT509` (real git, `slow`)
      - a branch checked out in any worktree, or named by another worktree's `rebase-merge/head-name`, `rebase-apply/head-name` or `BISECT_START`, refuses with `BROT504:checked-out`
      - a branch pushed without an upstream and not merged into HEAD passes brot's check and is deleted, with its backup ref
      - the `branch.<name>` config section is removed, and a failure to remove it is recorded, not raised
      - a symbolic `refs/heads/<name>` refuses at stage 4 with `BROT504:symbolic-ref`
      - the completeness rule (design §6.2 "Partial clones …"), tested here for a local branch; P05-TS11 and P05-TS25 use the same fixtures for a worktree and a stale entry
      - a local branch in a partial clone (blob filter, `extensions.partialclone`), in a depth-1 clone (`git rev-parse --is-shallow-repository` prints `true`) and in a `git clone --shared` clone (its `objects/info/alternates` lists the donor) refuses with `BROT504:partial-clone`, the message names the case, and no ref changes; a clean run with `GIT_ALTERNATE_OBJECT_DIRECTORIES` set refuses the same way
      - the direct check, on real git (`slow`). The fixture of the first Codex confirmation: a clone made with `--filter=blob:none --no-checkout` that keeps a local `topic` branch, whose remote is then removed and added again, so that no partial-clone setting is left, the clone is not shallow and has no alternates, and a blob of `topic` is missing. Cleaning `topic` refuses with `BROT504:partial-clone` at stage 4, in a dry run too; no backup ref exists, no ref changes, and the message quotes git's line about the missing object
      - the same fixture with a replace ref (`git replace`) that swaps the branch tip for a commit with an empty tree still refuses: the child environment of the walk carries `GIT_NO_REPLACE_OBJECTS=1` and `GIT_NO_LAZY_FETCH=1`, and the walk is given SHAs, not ref names
      - the walk's exact command (recording `GitCli`): the argument vector is `-c core.commitGraph=false rev-list --objects --missing=error <sha>…` after the options `GitCli` gives every call. On real git, a repository with a commit-graph file and one older commit object removed by hand refuses with `BROT504:partial-clone`; a complete repository with a commit-graph file passes
      - the environment of the four tests (the walk, the shallow test, the alternates test, the grafts test; recording `GitCli`): the child's environment holds none of the variables that `git rev-parse --local-env-vars` prints, except the `GIT_NO_REPLACE_OBJECTS=1` that brot sets, and it holds `GIT_NO_LAZY_FETCH=1`. The list is read from the installed git: with a fake git whose list has one more name, that name is removed too, and when the list cannot be read the clean refuses with `BROT504:partial-clone`
      - on real git, with these set in brot's own environment, the result of the four tests does not change (the fixture above still refuses, and a full clone still passes): `GIT_GRAFT_FILE` naming a file that gives the branch tip no parents, with no `info/grafts` file in the repository; `GIT_SHALLOW_FILE=/dev/null`; `core.commitGraph=true` given through `GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_0` and `GIT_CONFIG_VALUE_0`
      - every other git call of the same clean keeps the `GitCli` rules: it removes the six repository-selection variables and no more (recording `GitCli`)
      - a full clone with an `info/grafts` file in its common git directory refuses with `BROT504:partial-clone`, and the message names the grafts file
      - the symbolic-link refusal (not confirmed by any reviewer). The fixture of the second Codex confirmation: a repository whose `objects` directory is a symbolic link to another repository's `objects` directory, with separate refs, not shallow, with no alternates, no grafts and no partial-clone setting. The walk exits 0 there, and the clean still refuses with `BROT504:partial-clone`, the message names the link, and no ref changes. The same for a symbolic link in place of `objects/pack` and in place of one fan-out directory. The test is made with `fstatat` without following links (recording `FsPort`)
      - a walk that is stopped at the time limit (a `GitCli` fake that stalls), and a walk that exits non-zero for a reason other than a missing object, each refuse with `BROT504:partial-clone`; the first message says that the walk did not finish
      - the walk runs again in the step-10b repeat, so a blob removed from the store between stage 4 and step 10b refuses there with `BROT509`
      - a full clone passes: the walk exits 0 and the clean goes on
      - with the check bypassed in a fake, a symbolic ref to `refs/heads/valuable` substituted after step 10b at the same SHA: the `option no-deref` transaction deletes only the symbolic ref, and `valuable` survives
      - the base is the upstream remote's `HEAD` target when present, else the primary worktree's HEAD; with neither, only the "on a remote" test passes
- [x] [P05-TS18] Existence precedence (§2)
      - a `keep` object whose path is moved away stays `keep` through `object clean` stage 2 and `doctor --fix`, and is still `keep` when the path returns
      - a `quarantined` object with its original absent stays `quarantined`
      - `cleaning` and `cleaned` objects are never changed to `gone`; only `active`, `blocked` and `ready` become `gone`
- [~] [P05-TS19] Modes (FR-DEL-10, 12, 13)
      Missing: `--mode` through the binary on a worktree, branch or PR (the mode resolver and the plan text are tested); a check that step 10b runs for `trash`; the `directory = "hard"` project key (the test uses `file`).
      - mode precedence is flag, then per-type key, then global key, then `quarantine`
      - `trash` on Linux is `BROT203`
      - a project config with `delete.mode = "hard"`, `[delete.mode-by-type] directory = "hard"` or `evaluate.triggers` is rejected with `BROT203`
      - `hard` removes the item immediately: no `held` row remains and the row is `purged`
      - `trash` on macOS moves the item to the Trash and runs step 10b but no capture
      - `trash` of a `file` object that is a symlink moves the link itself to the Trash; its target is untouched
      - `--mode` on a worktree, a branch or a PR has no effect, and the plan prints `mode: not applicable`
- [x] [P05-TS20] Confirmation and batches (FR-DEL-6, FR-DEL-8, R6.3, R8.1)
      - an unregistered ID is `BROT301`, exit 3, nothing written
      - with no TTY and every check passing, the clean runs with no prompt and succeeds
      - at a TTY without `--yes` it prompts on stderr; `--no-input` without `--yes`, a declined prompt and an empty answer are `BROT205`
      - with several IDs the command continues past a failed object and exits 1; with one ID it exits with that object's code; `--fail-fast` stops at the first failure with its code
- [~] [P05-TS21] Network policy (NFR-2)
      Missing: a worktree of a real partial clone with a connection log (the branch check is tested); a test that blocker evaluation is the only other network step.
      - recording fakes assert that network calls happen only in step 2c (blocker evaluation), the stage-5 PR state read, and step 10c (`gh pr close`), per type; the recording `GitCli` sees no `fetch` and no `push` for any type
      - none happens in `canonicalize`, `locate`, `check` or `plan_clean` for git types, and none after a refusal
      - with a real partial clone, git calls in every stage make no network connection and write no object (`GIT_NO_LAZY_FETCH=1`), observed through the object store and a remote that logs connections
- [~] [P05-TS22] Writes per refusal: for every refusal code of every stage, the database difference equals exactly the stage's "May write" column in design §9.1 (stage 2: the correction or blocker states only; stages 1 and 3–9: nothing; step 10b and effect failures: the `override` action that step 10a wrote, the phase markers already written, the quarantine row left `abandoned`, and the release, nothing else)
      Missing: every refusal code of every stage. Each stage is covered through the binary with a whole-database diff (`tests/p05_writes.rs`), stage 4 with one key.
- [x] [P05-TS23] `GitCli` rules (§6.2)
      As built: the time-limit tests use 2 s and 20 s limits; the design limits are the constants of `src/git_run.rs`.
      - `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_COMMON_DIR`, `GIT_OBJECT_DIRECTORY` and `GIT_NAMESPACE` set in the parent do not reach the child
      - `GIT_TERMINAL_PROMPT=0` and `LC_ALL=C` are set on every call
      - every call carries `-c core.fsmonitor=false -c gc.auto=0 -c maintenance.auto=false`
      - `GIT_NO_LAZY_FETCH=1` is set on every call
      - a call that exits non-zero with empty stdout is `BROT103`, never a pass
      - a call that exceeds its time limit (120 s; 600 s for `git worktree remove`) is killed with its whole process group: `BROT102` for a `gh` call, `BROT103` for a `git` call
      - no child inherits the lock file's descriptor
- [x] [P05-TS24] Migration 4
      As built: the version-3 database is made by undoing migration 4 on a fresh one, not read from a stored fixture; the `insta` snapshot is of a freshly migrated database.
      - a fixture database at version 3 migrates to the `clean_claims` table, the six new `quarantine_items` columns (`attempt_token`, `area_id`, `capture_started_at`, `verified_at`, `destroy_started_at`, `restore_started_at`) and the `quarantine_items_one_live` index (`insta` schema snapshot)
      - a second `pending`/`held` row for one object is refused
      - a `proptest` over random clean, release, recovery and crash sequences asserts that a `clean_claims` row exists exactly while its object is `cleaning`, and that the members of a claim group gain and lose their rows in one transaction
- [x] [P05-TS25] Worktree removal, end to end on real git (`slow`)
      As built: "no git call inside `modules/`" is asserted against the fakes; the real-git test asserts the refusal and the unchanged entry.
      - the effects run in the §6.2 order: the backup-ref transaction, the repeat of step 10b when `--force` is selected, the marker, `git -c status.showUntrackedFiles=all worktree remove <path>`
      - a worktree with its branch checked out and a detached one both end `cleaned`, with the administrative entry gone and the backup ref resolving
      - an untracked file created after step 10b: git refuses, nothing is deleted, the claim is released with `BROT103`
      - a commit made on the branch after the backup refs are written is still on the branch after the removal
      - HEAD moved between step 10b and the backup transaction: the transaction fails, creates nothing, and the clean refuses with `BROT509`
      - under a cleared `dirty-tree`, a file created after the plan was shown and before the repeat of step 10b refuses with `BROT509`; otherwise the listed files are deleted
      - under a cleared `submodules`, the worktree is removed with one `--force`
      - under a cleared `dirty-tree` and `unpushed-commits`, when another process commits the modified file before brot's repeat of step 10b (the tree is clean, the files and the walk are unchanged), brot runs the plain command without `--force`
      - an unrelated worktree with a broken linking file is unchanged by the clean
      - the plan prints the command that brings the worktree back; running it gives a worktree at the backed-up commit
      - stale entry: a `gone` worktree that git still lists, whose entry has no `modules/` directory or an empty one, is cleaned by dropping the entry, after its HEAD and private refs are backed up from the entry
      - stale entry: the whole `partial-clone` rule still applies: a stale entry in a depth-1 clone, in a `git clone --shared` clone, and in the fixture of P05-TS17 (a blob of HEAD's history missing) each refuse with `BROT504:partial-clone`, and the entry stays
      - stale entry with submodule repositories (cleaning it is deferred to project P12): a linked worktree with an initialized submodule, its directory then removed without git, leaves an entry whose `modules/` directory is not empty. The clean refuses at stage 4 with `BROT504:submodules`, at once and not at stage 7; `--force` with `--override BROT504:submodules` clears nothing and the clean still refuses; the message says that the key cannot be cleared here and names `git worktree remove <path>` and `git worktree prune`; brot makes no git call inside `modules/` (recording `GitCli`); the entry and `modules/` are unchanged
      - stale entry: the same refusal for each case of the two final confirmations: a submodule commit on no remote-tracking branch, a staged file in a submodule repository's index, and a submodule paused in `git rebase -i --autostash`, whose autostash commit still resolves afterwards
      - stale entry: `<entry>/modules` that is a file, a symbolic link or a directory that cannot be listed refuses the same way; one that is an empty directory raises nothing
      - stale entry, staged changes: an entry whose `index` holds a staged new file and a staged modification refuses with `BROT504:dirty-tree`, and the plan lists both paths; with the key named, the plain command runs without `--force`. An index that equals HEAD raises nothing. A `diff-index` call that fails stops the clean with `BROT103` and never passes
      - stale entry: an entry with a paused rebase (`rebase-merge/`, with an autostash) refuses with `BROT504:operation-in-progress`, and a locked one with `BROT504:locked`; neither can be overridden
      - stale entry: the reflog (`logs/`), `ORIG_HEAD` and `COMMIT_EDITMSG` of the entry raise nothing and are gone after the clean (the owner-accepted loss of design §9.6, pinned here)
      - stale entry: a change between stage 4 and step 10b (a file staged into the entry's index through `GIT_DIR`, or a `modules/` directory that gains an entry) refuses in the step-10b repeat with `BROT509`
      - stale entry: a directory that is back at the path (moved away and back, with an ignored `.env`) refuses, with `BROT502` at step 2b or with `BROT509` when it returns after stage 2, and the directory survives
- [x] [P05-TS26] `doctor --fix --assume-lost <id> --reason <text>`
      As built: the six states and the states no table lists run against the fakes; one state (a held row whose item is missing) also runs through the binary. `--assume-lost` runs normal recovery first and refuses with `BROT503` when that changed anything (design §8.3 "As built (P05)").
      - refused for a `hook` or `unattributed` caller (`BROT402`), without `--reason` (`BROT201`), and with the lock held (`BROT508`)
      - refused with `BROT503` for a healthy `held` row, for an object a plain `doctor --fix` can end, and for a member of a claim group that is not its leader
      - for each state design §8.3 lists for `--assume-lost` (six today, each one that normal recovery reports and leaves unchanged), it ends the live row as `abandoned`, deletes the claim rows, sets the status from `locate` (`active` with `needs_validation`, or `gone`), records a `doctor-fix` action with `assume_lost`, and deletes or moves no file
      - an item it leaves in a quarantine directory still has its `record.json`
- [x] [P05-TS27] Limits and accepted losses (design §9.6) are asserted, not hidden; each test pins today's documented behavior so a change is visible
      - a writer with a file open writes into the quarantined item after capture
      - under a cleared `dirty-tree`, a file created after brot's repeat of step 10b is deleted by `git worktree remove --force`
      - an ignored file created after step 10b is deleted with the worktree
      - owner-accepted: a commit made on a detached HEAD after the backup transaction is on no ref after the removal
      - owner-accepted: a commit that only the worktree's reflog held is unreachable after the removal
      - an item quarantined beside its original shares that volume's fate: with the volume gone, the row's evidence is unavailable, `doctor` reports it, and `--assume-lost` records the loss
      - ~~in a live worktree, a submodule paused in `git rebase -i --autostash` raises only `submodules`; under that named override `git worktree remove --force` deletes the autostash commit unlisted~~ Closed by P15 (v0.8.1): the limit is gone. Such a submodule raises `operation-in-progress`, which no override clears, and the test that pinned the limit now asserts the refusal (`p15_a_live_submodule_autostash_refuses_with_operation_in_progress`)
- [-] [P05-TS28] The transfer: copy, verify, delete. Retired: the cross-volume copy is deferred to project P10 (design §9.7); the lines of this test are at commit `da7c3fc`. What P05 does for an item on another volume is tested in P05-TS05
- [-] [P05-TS29] Restore across volumes. Retired with the cross-volume copy (project P10); the lines of this test are at commit `da7c3fc`. The refusal of a restore whose original path is on another volume is tested in P05-TS05
- [~] [P05-TS30] Remote branch: `object clean` prints and runs nothing (design §6.2 "Remote branches in P05")
      As built: the result prints `run: git push '--force-with-lease=refs/heads/<name>:<sha>' <remote> :refs/heads/<name>`, `then: brot object mark-cleaned <id>` and a `then:` line saying brot writes no backup ref; the words "brot does not delete a remote branch" are not printed. Since P14 the no-tracking-ref refusal runs through the binary (`p14_a_remote_branch_without_its_tracking_ref_refuses_with_brot502`, `tests/p05_e2e.rs`): `BROT502`, exit 5, nothing written; its message is stage 2's "its existence cannot be confirmed: no remote-tracking ref; checking the remote needs the network" and does not give the `git fetch` command the line below promises (the plan's own refusal, which does, is not reached). Missing: the fetch-then-print and branch-already-deleted flows; `mark-cleaned` answering `BROT503` in a `--single-branch` clone; the stage-3 gates on a remote branch; a dry run compared with the real run.
      - with a tracking ref: the command exits 0 and prints on stdout that brot does not delete a remote branch, the command `git push --force-with-lease=refs/heads/<name>:<sha> <remote> :refs/heads/<name>` with the tracking ref's SHA, and `brot object mark-cleaned <id>`; the wording follows the cloud case of P06
      - nothing runs and nothing is written: the recording `GitCli` sees no `fetch`, no `push` and no `update-ref`; there is no claim row, no lock file, no backup ref and no status change, and the final status is not `cleaned`
      - the printed command works: run by the test against a local bare remote, it deletes the branch, and it is refused when the branch has moved on the remote; with a same-named tag `refs/tags/<name>` only the branch is deleted
      - with no tracking ref: step 2b refuses with `BROT502`, exit 5, writes nothing, prints no push command, and the message gives `git fetch <remote> refs/heads/<name>:refs/remotes/<remote>/<name>`; after that fetch the clean prints the leased command. When the branch is already deleted on the remote, that fetch fails, and `brot object mark-cleaned <id>` finishes the object, as the message says
      - after the printed push in an ordinary clone the tracking ref is gone and `object mark-cleaned` finishes; in a `--single-branch` clone the tracking ref stays, `mark-cleaned` answers `BROT503`, and after the printed `git update-ref -d refs/remotes/<remote>/<name> <sha>` it finishes
      - stages 1 to 5 still gate the print: an open blocker (`BROT503`), `needs_validation`, `keep`, a changed remote URL at step 2a (`BROT509`) and a symbolic tracking ref (`BROT504:symbolic-ref`) each refuse, and no command is printed
      - a dry run prints the same plan; the printed text says that brot writes no backup ref for a remote branch
- [x] [P05-T01] `check`, `plan_clean`, `execute` for `file`, `directory`, `worktree`, local `branch` and `pr`, and the print-only plan of a remote `branch`, per design §6.2. Starts with the spikes: the exclusive rename through `rustix` on Linux and macOS (V10), and the primitives of capture step 6 and of the deletion rule (V13: the flush of a directory, file flags, `fchmod` on an opened directory). The spikes run before the capture code, on Linux as well as macOS (V16)
      As built: the spikes ran in the foundation (V10, V13) and on Linux CI (V12, V16); design §18 "As built (P05)" has the results.
- [x] [P05-T02] Sanity-pass stage and deny-list merge rules (§9 stage 6, §13)
- [x] [P05-T03] `object clean` pipeline, the stage-10 claim group and `BROT508`, TTY confirmation, overrides, per-item results (R6.3)
- [x] [P05-T04] Delete modes, the same-volume `object restore`, `quarantine list|purge`, and `doctor --fix` recovery for `cleaning` objects and `held` rows; `trash` on macOS only
- [x] [P05-T05] Migration 4 (`src/migrations/004_clean_claims.sql`): the `clean_claims` table (with `leader_id` and `effect_started_at`), the six `quarantine_items` columns and the `quarantine_items_one_live` index; store methods for the claim group, finish and the one release path (§9 stage 10)
- [x] [P05-T06] Per-object advisory lock `<db-dir>/locks/obj_<id>.lock` (`File::try_lock`), taken by `object clean` (steps 10a–10e), `object restore`, `quarantine purge` and `doctor --fix`, and held by the brot process only; `<db-dir>` is taken from the resolved database path, for `migrate.lock` and `backups/` too
- [x] [P05-T07] Capture, then verify: the step-6a identity and walk manifest, the step-10b re-walk, the exclusive rename through `rustix` (no fallback), capture and move back in step 10c, the beside-item area `.brot-quarantine-<uid>/`, and the `hard` deletion after `destroy_started_at`
- [x] [P05-T08] Deny-list canonicalization (both forms of every entry), the extra protections (resolved database path, config files, `.git` internals, both kinds of quarantine area, linked worktrees in every plan), mount-point refusal, and the project-config restrictions of §13
- [x] [P05-T09] Override surface (§9.2): refusal keys, collected overridable refusals, `--override <key>`, `--force` selected only by `dirty-tree` and `submodules`, no prompt for a human reason, and the `override` action's `detail`; update `CONFORMANCE.md` for the new flag
      As built: `CONFORMANCE.md` records the new flags (2026-11-14 audit row).
- [x] [P05-T10] Status-by-command table (§9.4): the `BROT508` and `BROT503` guards in every writer, including `object register`, `mark-cleaned` on `quarantined`, and the hook route; the type check at registration
- [x] [P05-T11] Git effects: `git update-ref --stdin` transactions, per-attempt backup refs for HEAD and for a worktree's private refs, the worktree checks (locked, submodules, unpushed submodule commits, hidden changes, unborn HEAD, operation in progress), the stale-entry checks that read the administrative entry (its index, and the presence test for `modules/`; design §6.2 "Stale entry"), the printed leased push for a remote branch, and the `GitCli` environment, time limits and exit-status rules
- [x] [P05-T12] Stage 2 freshness: locator re-canonicalization, re-evaluation of `satisfied` blockers, the one-directional type-check correction, missing-parent as unknown, a `gone` worktree found present, and the read-only database open under `--dry-run`
- [x] [P05-T13] Worktree removal (design §6.2): the backup-ref transaction, the repeat of step 10b under `--force`, `effect_started_at`, `git worktree remove`, the outcome read from `git worktree list`, the plan's lists (ignored files, modified and untracked files, the command that brings it back), and the stale-entry plan
- [x] [P05-T14] Quarantine layout and identity (§9.5): `<area>/<machine_id>/<obj-id>/<n>/`, `area.json` and the area-marker lock `<db-dir>/locks/areas.lock`, `record.json` and the attempt token, exclusive attempt directories, component validation without following symlinks, payload-only deletion with the rule for read-only directories and user-immutable flags, the `EXDEV` fallback, and the empty-directory sweep on every exit path and in `doctor --fix`
- [x] [P05-T15] Phase markers and the §8.3 recovery tables (missing rows, captures, other claims, rows in `held`), and the one rule for `--assume-lost` with the states it covers
- [x] [P05-T16] Git hardening (§6.2): `option no-deref` and the `symbolic-ref` refusal, the `partial-clone` refusal with its direct check (the history walk with `-c core.commitGraph=false` and `GIT_NO_REPLACE_OBJECTS=1`, the environment cleared of git's repository-local variables, the shallow, alternates and grafts tests, and the symbolic-link refusal), the `operation-in-progress` and wider `checked-out` refusals, `hidden-changes` for existing paths only, the branch base, `GIT_NO_LAZY_FETCH=1`, `-c core.fsmonitor=false -c gc.auto=0 -c maintenance.auto=false`, and the process-group kill
- [x] [P05-T17] Mount detection and deny-list resolution (§9 steps 6c–6d, §13): mount table plus `STATX_MNT_ID` on Linux (V12) for every entry, files included, refusal when the table is unreadable, deny entries in written and fully resolved form, nested linked worktrees in every plan, and `deny.unprotect` covering a root's git directory
- [x] [P05-T18] New command surface (§12): `brot doctor --fix --assume-lost <id> --reason <text>` and `brot quarantine purge <id>…`, with their rows in the status-by-command table (§9.4) and `CONFORMANCE.md`
      As built: `CONFORMANCE.md` records both commands; `--assume-lost` and `--reason` require each other and `--fix`.
- [-] [P05-T19] The copy stage. Retired: the cross-volume copy is deferred to project P10 (design §9.7)
- [~] Regression Test Status
      2026-11-14, on the docs branch at v0.5.0 (macOS arm64): `make check`, `just all` (1024 tests), `just test-slow` (132 tests, the hook latency benchmark included) and `just msrv` pass, and the Linux cross-check is clean. By the coordinator's record, CI was green on all three jobs at `bbb6cb1`; CI of this head was not checked here. Two independent code reviews (Claude and Codex, two passes each) found no path that deletes data the caller did not agree to lose; every finding was fixed or recorded in design §9.6 and P14. Open: the owner's merge approval, the two owner questions of P14, and the Manual Verification below.

### Deliverable
Run on 2026-11-14 with the v0.5.0 debug binary in a sandbox (`BROT_DB`, `HOME` and every `XDG_*` variable in a scratch directory; caller: an agent session through `CODEX_THREAD_ID`), on the fixture of `tests/p05_e2e.rs`: a bare `origin.git`, a clone `x` whose `.gitignore` names `.env` and `target/`, and a linked worktree `x-fix` on branch `fix` with one commit pushed with its upstream, holding an ignored `.env` and `target/out`. Both objects were registered and validated first. The only change to the output: the scratch directory is shown as `<w>`.
```bash
$ brot object clean obj_1 --dry-run
obj_1 planned
  mode: not applicable
  effect: GitBackupRefs common_dir=<w>/x-fix refs=["refs/brot/backup/1/1 -> de7ef2d462b0526d97b00d39d1e78fdec2cbe67f"]
  effect: GitWorktreeRemove common_dir=<w>/x/.git force=false path=<w>/x-fix stale_entry=false
  path: <w>/x-fix
  path: <w>/x-fix/.env
  path: <w>/x-fix/.git
  path: <w>/x-fix/.gitignore
  path: <w>/x-fix/a.txt
  path: <w>/x-fix/fix.txt
  path: <w>/x-fix/target
  path: <w>/x-fix/target/out
  backup ref: refs/brot/backup/1/1 -> de7ef2d462b0526d97b00d39d1e78fdec2cbe67f
  ignored, deleted: .env
  ignored, deleted: target/
  undo: git -C <w>/x/.git worktree add <w>/x-fix fix
$ brot object clean obj_1
obj_1 cleaned
  (the same plan lines as the dry run)
$ git -C <w>/x rev-parse refs/brot/backup/1/1
de7ef2d462b0526d97b00d39d1e78fdec2cbe67f
$ brot object clean obj_2      # obj_2: branch fix on remote origin, with its tracking ref
obj_2 printed
  mode: not applicable
  run: git push '--force-with-lease=refs/heads/fix:de7ef2d462b0526d97b00d39d1e78fdec2cbe67f' origin :refs/heads/fix
  then: brot object mark-cleaned obj_2
  then: brot writes no backup ref for a remote branch and keeps nothing of its commits. Run the push in <w>/x/.git. In a --single-branch clone the tracking ref stays after the push; remove it with: git -C <w>/x/.git update-ref -d refs/remotes/origin/fix de7ef2d462b0526d97b00d39d1e78fdec2cbe67f
$ brot object mark-cleaned obj_2      # before the push
error[BROT503]: obj_2 still exists at <w>/x/.git#refs/heads/fix@origin=<w>/origin.git; the check was recorded
hint: the remote-tracking ref may be stale; run 'git fetch --prune origin' in <w>/x/.git, then retry
$ git push '--force-with-lease=refs/heads/fix:de7ef2d462b0526d97b00d39d1e78fdec2cbe67f' origin :refs/heads/fix   # run by hand in <w>/x/.git
To <w>/origin.git
 - [deleted]         fix
$ brot object mark-cleaned obj_2
obj_2  branch  <w>/x/.git#refs/heads/fix@origin=<w>/origin.git  cleaned  (agent)  [not verifiable]
```
Each command exited 0, except the `mark-cleaned` before the push (exit 5). There is no confirmation prompt because stdin was not a TTY. The checks a plan passed are not listed: a plan that reaches the end of the dry run with exit 0 has passed them, and a refusal is printed with its key. `tests/p05_e2e.rs` (`slow::deliverable_*`) runs the same scenario and asserts it.

### Automated Verification
- Local gate: `make check && just all && just test-slow && just msrv`. `just all` is `fmt-check`, `lint` (clippy with `-D warnings`), `typecheck`, `test` (nextest), `deny` and `no-tokio`; `just test-slow` runs every `slow` test, the hook latency benchmark included
- The Linux check: `cargo check --workspace --all-targets` for `x86_64-unknown-linux-gnu` with warnings as errors (a local cross-check; it runs no test)
- CI on macOS and Ubuntu: `make check`, `just fmt-check lint typecheck deny no-tokio`, `just test --profile ci`, the release binary linked without a system SQLite; on Ubuntu also `just test-slow-p05 --profile ci` (the `slow` tests of the P05 binaries, the `unshare -Urm` bind-mount test among them); and the `msrv-floor` job (`cargo check` on Rust 1.96)

### Manual Verification
- [x] Clean a real merged worktree and a local branch from an agent session with no TTY; confirm there is no prompt, that `brot object view <id>` shows the `clean` action, and that `refs/brot/backup/<id>/<k>` resolves
      Passed 2026-11-18, macOS arm64, brot v0.8.1, owner run in a throwaway `BROT_DB`: no prompt; `refs/brot/backup/1/1` and `refs/brot/backup/2/1` resolve.
- [ ] On Linux, with git 2.45.0 or newer, clean a file under a tmpfs `/tmp` in default mode, with the database on another volume. Confirm that it is quarantined beside its original, under `/tmp/.brot-quarantine-<uid>/`, with its `record.json`; that the result and `brot quarantine list` name that area; and that `brot object restore` brings it back
      Not run on Linux (the Ubuntu CI job covers this code). The macOS stand-in passed 2026-11-18: a file on an attached APFS disk image was quarantined beside itself on that volume and restored.
- [x] On macOS, clean a file with `--mode trash` from a session with no TTY; confirm that no dialog appears and that the file is in the Trash
      Passed 2026-11-18, macOS arm64, brot v0.8.1, owner run in a throwaway `BROT_DB`: brot cleaned the file (`obj_5`) from a session with no TTY, no dialog was reported, and the owner found the file in the Trash in Finder.
- [x] Clean a remote branch: confirm that brot prints the leased push and runs nothing, run the push by hand, then run `brot object mark-cleaned <id>`
      Passed 2026-11-18, macOS arm64, brot v0.8.1, owner run in a throwaway `BROT_DB`: brot printed the leased push and ran nothing; the owner ran it, and `mark-cleaned` recorded `clean-manual human` `[not verifiable]`.

---

## [-] Project P10: Cross-volume quarantine transfer (version not assigned)
**Retired (owner decision 2026-11-15):** P05 already handles the case safely: an item on another volume is held beside it, on its own volume, and restore refuses across volumes with `BROT509`.

**Goal/Requirement**: Move an item that is quarantined beside its original, on another volume than the central area, into the central area, and restore such an item across volumes.
- Requirement: FR-DEL-14, "A cross-volume quarantine is a copy, then verify, then delete." Design §9.7 records it as a departure, deferred by the owner's decision of 2026-11-14.
- What was designed and reviewed: the copy stage of design §9.5 at commit `da7c3fc` ("The transfer: copy, verify, delete" and the restore across volumes). It has the transfer steps T1 to T11, the restore steps R1 to R8, the transfer manifest, a copy that creates every entry exclusively, the flush rules, the verification against the manifest, the stability snapshots of the source, the rule for fresh entries, the file-system list, the backward-clock test, the `PRAGMA fullfsync` markers, six columns of migration 4 and their §8.3 recovery rows. Its tests and task are P05-TS28, P05-TS29 and P05-T19 at that commit, and its verification rows are V13 to V16.
- Why it was deferred: the second confirmation pass reproduced two ways, on APFS, for the copy to replace newer content with older (`docs/reviews/2026-11-14-s9-codex-round4-confirm-2.md`). (1) A program writes through a memory mapping; the file's times do not change, so every comparison passes. (2) A program writes to a file with several names through an open descriptor and restores its mtime; the comparison made before a later name is unlinked ignores ctime, so it passes.
- The open problem: a way to know that a source did not change between its copy and its deletion that also covers writable memory mappings and writers that preserve timestamps. Another comparison of metadata does not close either sequence.
- Until then (P05): an item on another volume stays quarantined beside its original, and shares that volume's fate (design §9.6).
- As built in P05 (v0.5.0): the capture into `<parent>/.brot-quarantine-<uid>/` is tested on a macOS disk image and on Linux `/dev/shm` (`tests/quarantine_volumes.rs`); a restore whose original path's parent is on another volume than the item refuses with `BROT509` and names both volumes. Design §9.7 "As built (P05)" lists the three deferrals.

**Out of Scope**
- Anything P05 already does for such an item: capture, restore, purge and `hard` by rename on the item's own volume.

### Tests & Tasks
- [ ] [P10-T00] Gate: a source-stability mechanism that closes both reproduced sequences, reviewed before any code, with the P05 pass rule (no blocker inside the threat model of design §9.0)
- [ ] [P10-TS01] The two reproduced sequences as tests: the mapped write and the timestamp-preserving write to a later hard-link name each leave the source intact and the item restorable
- [ ] [P10-TS02] The retired P05-TS28 and P05-TS29, revised for the new mechanism
- [ ] [P10-T01] The copy stage, starting from the design text at `da7c3fc`, with its migration, recovery rows and spikes (V13 to V16)
- [ ] Regression Test Status

### Deliverable
```bash
$ brot object clean obj_9      # a file under /tmp, with the database on another volume
obj_9  quarantined  (moved to the central area)
```

### Automated Verification
- `just all` passes on macOS and Linux

### Manual Verification
- On Linux, clean a file under a tmpfs `/tmp`; confirm it ends in the central quarantine area and that `brot object restore` brings it back

---

## [-] Project P11: Remote-branch deletion (version not assigned)
**Retired (owner decision 2026-11-15); superseded by `P31` (2026-12-17):** P05 kept remote-branch cleanup print-only; `P31` restores scoped `FR-DEL-7` by gating automatic remote-branch deletion on a matching merged GitHub PR (`backup-ref` + `--force-with-lease`, with `print` fallback for non-GitHub remotes and explicit `--mode hard`).

**Goal/Requirement**: brot deletes a remote branch itself, after keeping the branch's history where it can be restored from.
- Requirement: FR-DEL-7, "`brot` executes git-remote cleanup itself: it deletes remote branches", after fetching the branch and keeping its history under a local backup ref, with the delete leased to the recorded SHA. Design §9.7 records the delete as a departure, deferred by the owner's decision of 2026-11-14. Closing a PR is in P05.
- What was designed and reviewed: design §6.2 at commit `da7c3fc` ("Remote URLs" and "Remote-branch effects"). It has the effects `GitFetchPinned`, `GitBackupRef`, `GitPushDeleteLeased` and `GitTrackingRefDelete`, the never-overridable `remote-url` refusal with the recorded `fetch_url` and `push_url`, the direct history walk on the fetched tip, and the §8.3 recovery rows of a remote-branch claim. Its test is P05-TS06 at that commit, and its verification row is V11.
- Why it was deferred: this is the one clean in which brot itself removes the last ref that kept the commits, so everything rests on brot's backup ref. That this repository's refs alone keep the backup's objects is not established when an object store is shared at the file-system level. The second confirmation pass reproduced it: a repository whose `objects` directory is a symbolic link to another repository's passed all four completeness tests, and the other repository's garbage collection then removed the objects behind the backup ref (`docs/reviews/2026-11-14-s9-codex-round4-confirm-2.md`).
- The open problem: independent retention of the backup's objects. P05 adds a refusal for a symbolic link in place of `objects`, `objects/pack` or a fan-out directory; no reviewer has confirmed that it is enough.
- Until then (P05): `brot object clean` on a remote branch runs nothing, prints the leased push for a person to run, and asks for `brot object mark-cleaned <id>` afterwards (design §6.2 "Remote branches in P05", P05-TS30).
- As built in P05 (v0.5.0): the result is `printed`, exit 0, with a `run:` line holding the shell-quoted push, a `then: brot object mark-cleaned <id>` line, and a `then:` line saying brot writes no backup ref (P05 Deliverable). The lines of P05-TS30 that P05 left untested are listed in P05-TS30 and in P14.

**Out of Scope**
- Local branches, worktrees and PRs: P05.

### Tests & Tasks
- [ ] [P11-T00] Gate: a reviewed answer to the open problem, before any code, with the P05 pass rule
- [ ] [P11-TS01] The reproduced sequence as a test: the repository with a symbolic link for its `objects` directory refuses, or the branch can still be restored after the other repository's garbage collection
- [ ] [P11-TS02] The retired P05-TS06, revised
- [ ] [P11-T01] The remote-branch effects, starting from the design text at `da7c3fc`, with the `remote-url` refusal (the eighth never-overridable key) and the recovery rows
- [ ] Regression Test Status

### Deliverable
```bash
$ brot object clean obj_14     # a remote branch
obj_14  cleaned  (backup: refs/brot/backup/14/1)
```

### Automated Verification
- `just all` passes; the remote-branch cases run against a local bare remote

### Manual Verification
- Delete a real merged remote branch with brot, then restore it from the backup ref

---

## [-] Project P12: Hand-deleted worktrees with submodules, and submodule follow-ups (version not assigned)
**Retired (owner decision 2026-11-15):** P05 already handles the case safely: a hand-deleted worktree whose entry holds submodule repositories is refused (`BROT504:submodules`, which cannot be cleared there), and so is a live one whose entry holds a repository no submodule accounts for.

**Goal/Requirement**: Clean a worktree whose directory was removed by hand when its administrative entry still holds submodule repositories, and close the lesser points of the second reviewer's final confirmation (`docs/reviews/2026-11-14-s9-claude-round4-confirm-2.md`).
- The deferred clean: a stale entry whose `modules/` directory is not empty. In P05 brot refuses it with `BROT504:submodules`, which cannot be cleared in that plan, does not look inside those repositories, and tells the person to drop the entry with git (design §6.2 "Stale entry").
- Added during the P05 review (2026-11-14, review pass 1, B1/M2): a **live** worktree whose administrative entry's `modules/` holds a repository that no checked-out submodule accounts for, for example a submodule that was deinitialized or removed from the index while its repository stayed under the entry. Under a cleared `submodules`, `git worktree remove --force` would delete that repository, with whatever it holds, and nothing listed. In P05 the check fails with a `BROT504` error that no override clears, and the step-10b repeat stops the same way (`stale_entry::unaccounted_modules`; design §6.2 "As built (P05)"). Cleaning such a worktree needs the same `modules/` walk as the stale entry.
- What was designed and reviewed: the stale-entry table of design §6.2 at commit `da7c3fc`, with its rows for the submodule repositories under `modules/` (their commits on no remote-tracking branch, their indexes), the walk that finds them, and the P05-TS25 lines of that commit. The reviewer confirmed those rows.
- Why it was deferred: a paused operation inside a submodule repository under the entry had no test. A rebase with an autostash there is named only by `modules/<name>/rebase-merge/autostash`, and `git worktree remove` deleted it with no refusal (reproduced). The reviewer's smallest change: apply the operation-in-progress file tests to every repository the `modules/` walk finds.
- The reviewer's four lesser points:
  - In a live worktree, a paused operation inside a submodule raises only `submodules`; under that named override `git worktree remove --force` deletes its autostash unlisted. P05 lists this as a limit (design §9.6, P05-TS27).
  - An entry made with `git worktree add --no-checkout` has no index file. The index row of the stale-entry table then prints every tracked path as deleted, so `dirty-tree` is raised with nothing staged. It can be cleared by name.
  - A `BROT103` stop in the stale-entry plan leaves an entry that brot cannot clean; its message should name the git command that drops the entry.
  - The submodule command needs its explicit `--work-tree`: without it the call exits 128. Keep the note when the walk returns.

**Out of Scope**
- The live-worktree rules that the reviewer confirmed (`submodules`, `submodule-unpushed-commits`, the two keys that select `--force`): unchanged.

### Tests & Tasks
- [ ] [P12-TS01] The reproduced sequence as a test: a stale entry whose submodule is paused in `git rebase -i --autostash` refuses with `operation-in-progress`, and the autostash commit still resolves
- [ ] [P12-TS02] The retired stale-entry lines of P05-TS25 (submodule commits, nested submodules, submodule indexes, the walk's stops)
- [ ] [P12-TS03] One test per lesser point above
- [ ] [P12-TS04] A live worktree whose entry's `modules/` holds a repository no checked-out submodule accounts for: its commits on no remote-tracking branch, its staged content and a paused operation are listed or refused, as for a stale entry
- [ ] [P12-T01] The `modules/` walk of the stale-entry plan with the operation-in-progress tests, starting from the design text at `da7c3fc`
- [ ] [P12-T02] The four lesser points
- [ ] [P12-T03] The live-worktree case of P12-TS04, through the same walk, replacing the P05 error
- [ ] Regression Test Status

### Deliverable
```bash
$ brot object clean obj_21     # a worktree removed by hand, with a submodule that holds an unpushed commit
obj_21  refused  BROT504:submodule-unpushed-commits  (1 commit in modules/lib)
```

### Automated Verification
- `just all` passes; the stale-entry cases run on real git

### Manual Verification
- Remove a worktree directory that has an initialized submodule by hand, then clean it with brot

---

## [x] Project P18a: Faster CI (no release; CI only)
*(Disambiguated from `P18` in P20; previously shared the `P18` heading with `/clear` continuation links below. Landed in PR #28 and PR #30.)*

**Goal/Requirement**: cut the `ci` workflow's wall-clock time from about 5.3 min to about 2–3 min without dropping any test, and without raising billed minutes (the repo is private).
- Evidence (main run 45113306795): the ubuntu leg is one serial 5.6 min job. Cache restore 38 s, lints 37 s, test build 86 s (72 test binaries, full debuginfo), tests 48 s, `slow` tests 30 s, release build 48 s, cache save 33 s. The cache hits; only the three workspace crates rebuild.
- macOS is faster (1.8 min) because the private-repo `macos-latest` runner has more and faster cores than the 2-core `ubuntu-latest` runner.

**Out of Scope**
- Larger (paid) runners, nextest sharding, sccache.
- Splitting the macOS leg (macOS minutes bill at a multiple of Linux minutes).

### Tests & Tasks
- [x] [P18a-T01] Split the ubuntu leg: `test (ubuntu-latest)` builds and runs the tests and the P05 `slow` tests; `lints and release (ubuntu-latest)` runs the lints and the V7 release check in parallel
- [x] [P18a-T02] `CARGO_PROFILE_DEV_DEBUG: line-tables-only` for the dev and test builds (smaller, faster links and caches; backtraces keep file:line)
- [x] [P18a-T03] `Swatinem/rust-cache` saves only on `main`; PR runs restore `main`'s cache and skip the 15–57 s save (PR-scoped caches are not reusable by other PRs)
- [x] [P18a-TS01] The PR's CI runs the same tests as before: nextest's "Starting N tests across M binaries" counts match `main` on both OSes, doctests and V7 run on both OSes
      PR #28: ubuntu 1173 tests / 72 binaries and 137 `slow` / 31 binaries; macOS 1176 / 72; V7 passes on both. Runners: ubuntu 2 cores, macOS 5 cores.
- [x] Regression Test Status: PR #28 CI green. Wall-clock 4.4 min cold (no cache), 2.2 min warm (was 4.7–6.2 min).

### Automated Verification
- `actionlint .github/workflows/ci.yml` passes
- PR CI green; wall-clock measured cold and warm

### Manual Verification
- None

---

## [x] Project P18: `/clear` continuation links for Codex, Muse and OpenCode (v0.8.5)
**Goal/Requirement**: after `/clear`, brot links the old session to the new one (`continues`) on every harness, not only Claude Code. P17's captures show why the current rule misses them: it needs `SessionEnd reason=clear` from the same process, and only Claude Code sends that (owner decision 2026-11-26 to extend it).
- **Muse:** the old session ends with `reason: other`, then `SessionStart source: clear` follows from the same `muse-bin-*` process (V8 captured). Rule: on `source: clear`, link from the session of the same process (PID and start time) that ended most recently, with no later start.
- **Codex:** no `SessionEnd` for the old session, and the hook's process chain is unknown (V8). First capture the Codex hook's parent chain; if it reaches the `codex` process, link from the same process's still-open session and mark it ended (`clear`).
- **OpenCode:** no hook process. The plugin knows the previous root session in its own server; add an optional `clearedFrom` field to `session-created` (contract change) and link from it.

**Out of Scope**
- Linking across processes or machines.
- Changing Claude Code's existing rule.

### Tests & Tasks
- [x] [P18-TS01] Muse: replaying `SessionEnd.before-clear.json` then `SessionStart.clear.json` from one process links `continues`; a different process links nothing
- [x] [P18-TS02] Capture the Codex hook's parent chain (V8) with the P17 launcher
      Captured 2026-11-26: the direct parent is the native `codex` binary (`…/vendor/aarch64-apple-darwin/bin/codex`), no shell between; brot now records the Codex harness PID.
- [x] [P18-TS03] Codex: `SessionStart source=clear` from the same process links the open session and ends it; no link without a harness PID
- [x] [P18-TS04] OpenCode: `session-created` with `clearedFrom` links `continues`; without it, nothing changes
- [x] [P18-T01] Extend `continued` in `crates/core/src/service/hook.rs` per harness; contract §2 and design §10.3
- [x] [P18-T02] Plugin (bitrot-sanitation-skill): OpenCode module sends `clearedFrom`; plugin release (hook-file change: release notes must flag it only if declarations change)
      Done 2026-11-26: plugin v0.1.1 (PR #12, tag on `47fbc0c`). Sent only when exactly one other root is live in the server; hooks unchanged. Verified against brot 0.8.5: `ses_NEW continues ses_OLD` (`payload.clearedFrom`). brot v0.8.5 (PR #35, tag on `0264343`).

---

## [x] Project P19: Antigravity (`agy`) harness support (schema v6; shipped ahead of v0.8.5)
*(Recorded retroactively in P20. Landed in PR #31, merge commit `39c8fcc`, merged 2026-11-25.)*

**Goal/Requirement**: add first-class support for Google Antigravity (`antigravity` / `agy`) as a 5th harness across hook ingestion, context injection, attribution, schema migration, and `brot doctor`.
- Hook events: `SessionStart` (`session-start`), `PostToolUse` (`post-tool-use`: `run_command`, `write_file`, `write_to_file`), `Stop` (`stop` → `ExecutionEnded`, keeping the session active).
- Output contract: JSON envelope on stdout (`{"injectSteps":[{"systemMessage":{"systemMessage":"<text>"}}]}` with context, `{}` on handled events with no context).
- Attribution via `ANTIGRAVITY_CONVERSATION_ID`; `~/.gemini` excluded from automatic file registration.
- `brot doctor` inspects global `~/.gemini/config/hooks.json`, installed plugins `~/.gemini/config/plugins/*/hooks.json`, and workspace `<cwd>/.agents/{hooks.json,plugins/*/hooks.json}` plus `config.json` disabled flags.

**Out of Scope**
- `PreToolUse` raw-delete guard (deferred to P24).
- Subagent hook events or `harness_pid` detection (not exposed by Antigravity).

### Tests & Tasks
- [x] [P19-TS01] Adapter, dispatcher, context-envelope, migration v6, and `doctor` fixture tests (`tests/fixtures/hooks/antigravity/`, `tests/fixtures/harness-config/antigravity/`, `tests/hook_adapters.rs`, `tests/hook_dispatch.rs`, `tests/cli_hook.rs`, `tests/cli_doctor.rs`, `tests/migrations.rs`)
- [x] [P19-T01] `Harness::Antigravity` model, `src/migrations/006_antigravity_harness.sql`, `crates/core/src/hook/antigravity.rs`, `ANTIGRAVITY_CONVERSATION_ID` context resolution, `src/harness_config.rs`, and `docs/hook-contract.md` §2/§4/§8
- [x] Regression Test Status: PR #31 (`39c8fcc`) CI green on Ubuntu and macOS. Companion plugin shipped in `bitrot-sanitation-skill` PR #11.

### Automated Verification
- `just all` and migration/adapter/doctor snapshots green in PR #31

### Manual Verification
- Live Antigravity plugin deployment and `brot doctor` 5/5 firing verification tracked in Completion Chain Link 3 (`OPS`).

---

## [x] Project P20: CLI closeout, tracking hygiene & unstarted `SessionEnd` fix (v0.8.6)
**Goal/Requirement**: fix the Claude Code `--resume`/`--fork-session` spurious unstarted `SessionEnd` bug surfaced in PR #29, reconcile tracking/verification drift in `PROJECTS.md` and `docs/design.md` §18, close local T4 Q5 banner drift, and seed the single living handoff ledger (`docs/plans/2026-12-04-brot-completion-chain-handoff.md`) for the 8-link completion chain.
- Unstarted `SessionEnd`: when `EventKind::SessionEnd` arrives for a `(harness, session_id)` that does not exist in `sessions`, do NOT auto-create an ended `unknown` session row; record `hook_events` with `outcome = 'ignored'` (`IgnoreReason::UnstartedSession`, `session_id = NULL`) and leave `sessions` untouched.
- Existing sessions: `SessionEnd` for an already-registered session still revives (if `presumed-dead`), stamps `last_event_at`, and marks it `ended` (keeping the first end on repeat).

**Out of Scope**
- Changing `SubagentStop` or non-`SessionEnd` auto-create behavior.
- Track 2 Phase 2 feature implementation (scoped below as `P21`–`P24`).

### Tests & Tasks
- [x] [P20-TS01] Unstarted `SessionEnd` (Claude Code `SessionEnd.unstarted.json`, Codex, Muse, OpenCode `session-deleted`) creates no `sessions` row, records `hook_events.outcome = 'ignored'` (`IgnoreReason::UnstartedSession`, `session_id = None`), and writes no `hook.log` line (`tests/hook_dispatch.rs`, `tests/cli_hook.rs`, `crates/core/src/hook/dispatch.rs`)
- [x] [P20-TS02] `SessionEnd` for an already-registered session still ends it normally with `outcome = 'ok'` and `session_id = Some(id)`, and a second end keeps the first reason (`tests/hook_dispatch.rs`)
- [x] [P20-T01] Add `IgnoreReason::UnstartedSession` and `Applied.ignored`; update `HookHandler::apply` (`EventKind::SessionEnd`), `handle()`, `tests/hook_bench.rs`, `docs/hook-contract.md`, `tests/fixtures/hooks/claude-code/README.md`, and `docs/design.md` §10.3
- [x] [P20-T02] Seed `docs/plans/2026-12-04-brot-completion-chain-handoff.md`, disambiguate `P18a`/`P18`, record `P19`/`P20`, scope `P21`–`P24`, refresh `docs/design.md` §18 (`V2`, `V4`, `V5`, `V9`), and add superseded banner to `~/c/prompts/T3-output/requirements.md` (T4 Q5)
- [x] [P20-T03] Bump workspace version `0.8.5` → `0.8.6`, run `make check`, `just all`, and `just test-slow`, merge PR, tag `v0.8.6`, reinstall `~/.cargo/bin/brot`
- [x] Regression Test Status: `make check`, `just all`, `just test-slow` green.

### Deliverable
```bash
$ brot --version
brot 0.8.6
$ brot hook claude-code session-end < tests/fixtures/hooks/claude-code/SessionEnd.unstarted.json
# exits 0, creates 0 sessions rows, records hook_events(outcome='ignored', session_id=NULL)
```

### Automated Verification
- `make check`, `just all`, and `just test-slow` pass with 0 warnings and all snapshots green

### Manual Verification
- Verify `brot --version` prints `brot 0.8.6` after `cargo install --path ~/c/bitrot-sanitation --locked`

---

## [x] Project P21: Post-compaction context (`SL-04`) & machine-readable capabilities (`DEP-08`/`DS-03`)
**Goal/Requirement**: re-inject bounded session context on `brot hook <harness> post-compact` so agents remember tracked objects and blockers after context compaction without changing any existing hook declaration (`HC-06a`), and expose a machine-readable capabilities/schema block in `brot --version -o json` so plugins can check feature support cleanly (`DEP-08`, `DS-03`).
- Requirements: T4 `SL-04`, `DEP-08`, `DS-03`; CLI `FR-STAT-7`, `NFR-3`.
- Post-compaction output: render a bounded context summary (same 4,096-byte / 25-line / 200-char sanitization rules as `session-start`, including active/blocked related objects and open blockers) using each harness's `PostCompact` / context envelope (`hookSpecificOutput` with `hookEventName: "PostCompact"` on Claude Code/Codex/Muse, `{"context": "..."}` on OpenCode; empty when nothing to report). Never spawn a background network refresh on `post-compact` (`NFR-2`).
- Version JSON: extend `brot --version -o json` with additive fields (`schema_version` and `capabilities`, e.g., `["post-compact-context"]`) while keeping existing `version`, `commit`, and `built` fields backwards-compatible.

**Out of Scope**
- Changing existing hook commands in `bitrot-sanitation-skill` (hooks already declare `post-compact`).
- Storing or enforcing cleanup policy (P22) or pre-tool guard (P24).

### Tests & Tasks
- [x] [P21-TS01] `post-compact` with related active/blocked objects or cleared/open blockers emits bounded context for Claude Code, Codex, Muse, and OpenCode, never starts a background refresh, and stays within the 4,096-byte / 25-line cap
- [x] [P21-TS02] `post-compact` with no related objects or blockers emits nothing (empty stdout) and still stamps `last_event_at`
- [x] [P21-TS03] `post-compact` rendering failure skips context and commits `last_event_at` (`outcome = ok`, code-only line in `hook.log`), matching `session-start` fail-open semantics
- [x] [P21-TS04] `brot --version -o json` includes `version`, `commit`, `built`, `schema_version`, and `capabilities` (snapshot + schema test)
- [x] [P21-T01] Render post-compaction FYI context in `crates/core/src/service/fyi.rs` and dispatch it on `EventKind::Compacted` in `crates/core/src/service/hook.rs` + `crates/core/src/hook/output.rs`
- [x] [P21-T02] Add `schema_version` and `capabilities` to `brot --version -o json` (`crates/cli/src/lib.rs`, `src/main.rs`) and update snapshots
- [x] [P21-T03] Update `docs/hook-contract.md` (§2, §4), `docs/design.md` (§10, §12.1, §15), and the chain handoff ledger
- [x] Regression Test Status: `make check`, `just all` (1,205 nextest tests + doctests + `cargo deny` + `no-tokio`), `just test-slow` (143 slow tests), `just msrv` (Rust 1.96), and companion skill `tests/hooks.py` (74 fixture replays) all green.

### Automated Verification
- `make check`, `just all`, and `just test-slow` pass

### Manual Verification
- `brot --version -o json` prints valid JSON with `schema_version` and `capabilities`

---

## [x] Project P22: Configurable stored cleanup policy (`C-2`/`D-3`/`SK-17`/`SK-18`/`DEP-14`/`DEP-15`)
**Goal/Requirement**: reopen `D-3` (owner authorization 2026-12-04, Q1.B) to store a configurable cleanup policy in layered `brot_config.toml`, classify clean-plan checks into explicit risk levels (`low`, `soft-risk`, `hard-stop`), expose the effective policy to agents and humans, and enforce it in `brot object clean`.
- Requirements: T4 `C-2`, `SK-17`, `SK-18`, `DEP-14`, `DEP-15`; CLI `FR-DEL-8`, `FR-DEL-9`, design §9 & §13.
- Policy spectrum (`[clean] policy`): `confirm-each`, `confirm-batch`, `auto-low-risk`, `auto`, `direct` (default `auto`, preserving D-3 autonomy semantics where clean checks pass).
- Layer safety (`§13`): a project config file (`.brot/brot_config.toml`) may tighten policy (more confirmation) but MUST NOT loosen policy beyond the user/system/default layer (`BROT203`, exit 2), because cloned repos can carry project config.
- Risk classes (`DEP-15`): every clean plan (`--dry-run` / JSON / table) reports each check's risk class (`low`, `soft-risk`, `hard-stop` — deny-list / never-overridable refusals are always `hard-stop`) plus the effective cleanup policy.
- Enforcement: `brot object clean` enforces the effective policy for agent/hook/unattributed callers (requiring human confirmation/consent or `--on-behalf-of user --yes` as dictated by the policy, refusing with `BROT205` / `BROT402` when policy forbids autonomous execution) while keeping `deny` hard-stops never overridable.
- Policy inspection: expose effective policy and source layer via `brot config view [--show-origin]` and `brot config validate` (matching design §12.1 / R5.7 / R5.8) with `--json`, plus clean plan JSON/table output.

**Out of Scope**
- Selectable soft-delete modes for worktrees, branches, and PRs (P23).
- Pre-tool raw-delete guard (P24).

### Tests & Tasks
- [x] [P22-TS01] Config parsing & merge tests for `[clean] policy` (`confirm-each`, `confirm-batch`, `auto-low-risk`, `auto`, `direct`), invalid values (`BROT203`), and project-layer loosening refusal (`BROT203`) while allowing project-layer tightening (`crates/core/src/config.rs`, `tests/config.rs`)
- [x] [P22-TS02] Clean-plan risk classification tests: every plan entry carries `risk_class` (`low`, `soft-risk`, `hard-stop`) and `effective_policy` in JSON and human output (`crates/core/src/clean/policy.rs`, `crates/core/src/clean/plan_view.rs`, `tests/clean_policy.rs`)
- [x] [P22-TS03] Policy enforcement tests in `brot object clean`: `confirm-each` / `confirm-batch` require explicit consent; `auto-low-risk` permits clean zero-risk items autonomously and gates `soft-risk`; `auto` / `direct` follow documented risk rules; `hard-stop` is never bypassed (`crates/core/src/clean/policy.rs`, `crates/core/src/service/clean/tests.rs`, `tests/clean_policy.rs`)
- [x] [P22-TS04] `brot config view [--show-origin]` & `brot config validate` JSON + table snapshots showing effective policy, layer source, and safety defaults (`crates/cli/src/config.rs`, `tests/config.rs`)
- [x] [P22-TS05] Advertise `"cleanup-policy"` in `brot --version -o json` `capabilities` (`crates/cli/src/lib.rs`, `tests/cli/main.rs`)
- [x] [P22-T01] Extend `Config` (`crates/core/src/config.rs`) with `[clean] policy` + `origin_layers` + strict ordering check against project-layer loosening
- [x] [P22-T02] Add risk classification and policy metadata to clean planning (`crates/core/src/clean/policy.rs`, `crates/core/src/clean/plan_view.rs`, `crates/core/src/clean/model.rs`)
- [x] [P22-T03] Enforce policy in `crates/core/src/service/clean.rs` + `pipeline.rs` and `crates/cli/src/clean.rs`; add `brot config view [--show-origin]` / `validate` in `crates/cli/src/config.rs`
- [x] [P22-T04] Update `docs/design.md` (§9, §12, §13, §14, §15), `docs/requirements.md` (note D-3 Phase 2 amendment), and the chain handoff ledger
- [x] Regression Test Status: `make check`, `just all` (1,217 nextest tests + doctests + `cargo deny` + `no-tokio`), `just test-slow` (143 slow tests; 1,360 total passing), `just msrv` (Rust 1.96), and companion skill `tests/hooks.py` (`ok replay (74 payloads)`, `ok stability`) all green.

### Automated Verification
- `make check`, `just all`, and `just test-slow` pass

### Manual Verification
- Inspect `brot object clean --dry-run -o json` and verify `effective_policy` and `risk_class` fields

---

## [x] Project P23: Selectable soft-delete modes beyond local files (`C-4`/`D-4`/`SK-21`/`SK-22`/`DEP-16`)
**Goal/Requirement**: reopen `D-4` (owner authorization 2026-12-04, Q1.B) to support selectable soft-delete modes for non-file object types (`worktree`: `archive`, local `branch`: `backup-ref`, `pr`: `close` keeping branch) plus `brot object restore` for archived worktrees and backed-up branches.
- Requirements: T4 `C-4`, `SK-21`, `SK-22`, `DEP-16`; CLI `FR-DEL-4`, `FR-DEL-10`, `FR-DEL-11`, design §6.2 & §9.5.
- Worktree `archive` mode (`--mode archive` or `[delete.mode-by-type] worktree = "archive"`): before removing the linked worktree, pin HEAD under `refs/brot/backup/<object-id>` AND capture staged/unstaged diff patch plus any untracked files into a `brot`-managed archive bundle inside the quarantine area, recording an archive/quarantine row so `brot object restore <id>` recreates the worktree at its original path and reapplies the archived state (refusing with `BROT507` if the target path is occupied).
- Local-branch `backup-ref` mode (`--mode backup-ref` or `[delete.mode-by-type] branch = "backup-ref"`): explicitly pin the branch head under `refs/brot/backup/<object-id>` before deleting the local ref, record the backup ref metadata so `brot object restore <id>` recreates `refs/heads/<name>` from `refs/brot/backup/<object-id>` (refusing with `BROT507` if the branch already exists).
- PR `close` mode (`--mode close` or `[delete.mode-by-type] pr = "close"`): close an open PR via `gh pr close` while explicitly preserving its remote head branch (no `--delete-branch`), recording the preserved branch name in the action log and clean output.
- Project-layer safety (`§13`): disallow `hard` in project config as before; allow soft modes (`archive`, `backup-ref`, `close`) per type; reject invalid type/mode combinations with `BROT201`/`BROT203`.

**Out of Scope**
- Remote-branch deletion (`P11` stays retired `[-]`).
- Cross-volume file copy (`P10` stays retired `[-]`).
- Pre-tool raw-delete guard (P24).

### Tests & Tasks
- [x] [P23-TS01] Config and `--mode` resolution tests: valid modes per object type (`file`/`directory`: `quarantine`/`trash`/`hard`; `worktree`: `archive`/`hard`; local `branch`: `backup-ref`/`hard`; `pr`: `close`), invalid type/mode pairs fail with `BROT201`/`BROT203` (`crates/core/src/config.rs`, `crates/core/src/clean/mode.rs`, `crates/core/src/clean/policy.rs`, `tests/clean_soft_delete_modes.rs`)
- [x] [P23-TS02] Worktree `archive` + `brot object restore` end-to-end test on real git (`slow`): captures HEAD backup ref, uncommitted diff, and untracked files; removes worktree; `brot object restore` recreates worktree and restores working tree state; refuses `BROT507` if path occupied (`tests/clean_soft_delete_modes.rs::slow::p23_ts02_worktree_archive_and_restore_round_trip`)
- [x] [P23-TS03] Local-branch `backup-ref` + `brot object restore` end-to-end test on real git: deletes local branch while keeping `refs/brot/backup/<id>`, `brot object restore` recreates branch at exact SHA and refuses `BROT507` if branch already exists (`tests/clean_soft_delete_modes.rs::p23_ts03_local_branch_backup_ref_and_restore`)
- [x] [P23-TS04] PR `close` mode test (fake `ForgePort` + stub `gh`): closes open PR without deleting remote branch and records the preserved branch ref in plan/outcome JSON and `action_log` (`crates/core/src/clean/forge.rs`, `tests/clean_soft_delete_modes.rs::p23_ts04_pr_close_mode_preserves_head_branch`)
- [x] [P23-TS05] Advertise `"soft-delete-modes"` in `brot --version -o json` `capabilities` (`crates/cli/src/lib.rs`, `tests/cli/main.rs`)
- [x] [P23-T01] Extend `DeleteMode` and `clean::mode::resolve` for `archive`, `backup-ref`, and `close` (`crates/core/src/clean/mode.rs`, `crates/core/src/config.rs`, `crates/cli/src/commands.rs`)
- [x] [P23-T02] Implement worktree archive capture & restore (`crates/core/src/clean/effects/worktree_archive.rs`, `crates/core/src/clean/effects/worktree.rs`, `crates/core/src/clean/git/removal.rs`, `crates/core/src/service/quarantine.rs`, `crates/core/src/clean/recovery.rs`, Migration 7 `src/migrations/007_soft_delete_modes.sql`)
- [x] [P23-T03] Implement local-branch `backup-ref` restore and PR `close` (keep branch) mode handling (`crates/core/src/clean/effects/branch.rs`, `crates/core/src/clean/effects/pr.rs`, `crates/core/src/clean/git/branch.rs`, `crates/core/src/clean/forge.rs`, `crates/core/src/service/quarantine.rs`, `crates/core/src/service/clean.rs`, `src/adapters.rs`)
- [x] [P23-T04] Update `docs/design.md` (§3.2, §6.2, §9.5, §13, §15), `docs/requirements.md` (note D-4 Phase 2 amendment), and the chain handoff ledger
- [x] Regression Test Status: `make check`, `just all` (1,225 nextest tests + doctests + `cargo deny` + `no-tokio`), `just test-slow` (144 slow tests; 1,369 total passing), `just msrv` (Rust 1.96), companion skill `tests/hooks.py` (`ok replay (74 payloads)`, `ok stability`), and manual scratch worktree archive/restore + local-branch backup-ref/restore E2E all green.

### Automated Verification
- `make check`, `just all`, and `just test-slow` pass (including real-git worktree archive/restore and branch backup-ref/restore tests)

### Manual Verification
- Archive and restore a scratch linked worktree and a scratch local branch using `brot object clean --mode archive` / `--mode backup-ref` and `brot object restore`

---

## [x] Project P24: Pre-tool raw-delete guard (`FR-HOOK-16`/`Q-GUARD`/`DEP-10`/`OOS-3`, v0.9.0)
**Goal/Requirement**: implement an optional, configurable pre-tool raw-delete guard inside the already-declared `brot hook <harness> pre-tool` entry point (zero Codex/Muse hook text change, preserving `HC-06a`), plus Antigravity `PreToolUse` JSON decision output support, staying strictly within the 100 ms p95 tool-hook latency budget, and cut `v0.9.0`.
- Requirements: T4 `HC-07a`, `DEP-10`; CLI `FR-HOOK-7`, `FR-HOOK-16`, `Q-GUARD`, `OOS-3`.
- Guard config (`[guard] mode = "off" | "warn" | "block"`, default `"off"`):
  - `off` (default): preserve v1 pass-through behavior (`ignored` / no output; `{}` / allow on Antigravity) so existing users see zero surprises until opted in.
  - `warn`: detect raw destructive shell commands targeting tracked objects or brot-managed/deny-listed paths (`rm -rf`, `git worktree remove`, `git branch -D`, `gh pr close`, etc.) and emit a non-blocking harness-native warning / `additionalContext` instructing the agent to use `brot object clean <id>`.
  - `block`: emit the harness-native pre-tool deny/block JSON envelope naming the matched object ID(s) or protected path and the exact `brot object clean` command, while keeping exit code 0 (`FR-HOOK-8`) and staying fail-open on DB/config errors.
  - Project-layer safety (`§13`): a project `.brot/brot_config.toml` may tighten guard mode (`off → warn → block`) or leave it unset, but MUST NOT weaken `[guard] mode` below the user/system layer (`BROT203`, exit 2).
- Scope & performance: parse raw-delete commands using the pure `core::recognize` shell scanner (no external process spawns on the fast path when no destructive verb is present; p95 < 100 ms verified in `tests/hook_bench.rs`).
- Release `v0.9.0`: bump workspace version to `0.9.0`, update `capabilities` (`"pre-tool-guard"`), merge via `pr-merge-flow`, tag `v0.9.0`, reinstall `~/.cargo/bin/brot`, and spawn Link 8 (`S02`).

**Out of Scope**
- Modifying hook declarations in `bitrot-sanitation-skill` (handled in Link 8 `S02`; Claude Code, Codex, Muse, and OpenCode already invoke `brot hook <h> pre-tool`).
- Blocking non-destructive commands or adding network calls to hooks (`NFR-2`).

### Tests & Tasks
- [x] [P24-TS01] Pure shell raw-delete detector tests (`crates/core/src/recognize/tests.rs::p24_ts01_pure_shell_raw_delete_detector`): recognizes `rm`/`rmdir`/`unlink`, `git worktree remove`, `git branch -d/-D`, `gh pr close` against tracked objects and deny-listed paths; ignores safe commands (`ls`, `git status`, `brot object clean`, echo/quoted strings)
- [x] [P24-TS02] Config `[guard] mode` (`off`/`warn`/`block`, default `off`) tests (`crates/core/src/config.rs::p24_ts02_guard_mode_parsing_and_layer_rules`, `tests/config.rs::p24_ts02_*`): invalid values rejected (`BROT203`), project-layer weakening rejected (`BROT203`), project-layer tightening allowed
- [x] [P24-TS03] Hook dispatcher + harness output envelope tests for `pre-tool` across Claude Code, Codex, Muse, OpenCode, and Antigravity (`PreToolUse` decision JSON) in `off`, `warn`, and `block` modes, plus fail-open behavior when DB/config is unavailable (`tests/hook_adapters.rs`, `tests/hook_dispatch.rs`, `tests/cli_hook.rs`, `tests/hook_context.rs`)
- [x] [P24-TS04] Performance budget test (`tests/hook_bench.rs` `slow`): `pre-tool` p95 < 100 ms on both benign commands (6.3 ms p95) and guarded destructive commands (`rm -rf`: 7.5 ms p95; `git branch -D`: 18.5 ms p95)
- [x] [P24-TS05] Advertise `"pre-tool-guard"` in `brot --version -o json` `capabilities` (`crates/cli/src/lib.rs`, `tests/cli/main.rs`)
- [x] [P24-T01] Add `[guard] mode` to layered config (`crates/core/src/config.rs`, `crates/cli/src/config.rs`) and `EventKind::PreToolUse` parsing across adapters (`claude_code`, `codex`, `muse`, `opencode`, `antigravity`)
- [x] [P24-T02] Implement pure raw-delete command recognizer + deny-list ancestor check + store match against tracked objects and deny list (`crates/core/src/recognize/delete.rs`, `crates/core/src/clean/deny.rs`, `crates/core/src/service/guard.rs`, `crates/core/src/service/hook.rs`, `src/hook.rs`)
- [x] [P24-T03] Render per-harness pre-tool warn/block envelopes (`crates/core/src/hook/output.rs`) and update `docs/hook-contract.md`, `docs/design.md`, and `docs/requirements.md`
- [x] [P24-T04] Bump workspace version to `0.9.0`, update chain handoff ledger, run `make check`, `just all`, `just test-slow`, merge PR, tag `v0.9.0`, and reinstall `~/.cargo/bin/brot`
- [x] Regression Test Status: `make check`, `just all` (1,233 nextest tests + doctests + `cargo deny` + `no-tokio`), `just test-slow` (144 slow tests; 1,377 total passing; `hook_bench` `pre-tool` p95: 6.3 ms benign / 7.5 ms `rm -rf` / 18.5 ms `git branch -D`), `just msrv` (Rust 1.96), and companion skill `tests/hooks.py` (`ok replay (74 payloads)`, `ok stability`) all green.

### Automated Verification
- `make check`, `just all`, and `just test-slow` (including `hook_bench` p95 < 100 ms) pass

### Manual Verification
- [x] Test `brot hook claude-code pre-tool` and `brot hook antigravity pre-tool` with `[guard] mode = "warn"` and `"block"` against a scratch registered object (verified `off`, `warn`, and `block` stdout JSON envelopes and exit 0 / empty stderr across both harnesses)

---

## [x] Project P25: Ignored and reversible nested repositories (version not assigned)
**Goal/Requirement**: safely unblock cleanup of Git worktrees and reversible `directory` objects containing nested/bare repositories (such as SwiftPM `.build/SourcePackages/{checkouts,repositories}` and their initialized nested submodules), replace single-hit `BROT505` errors with typed, grouped diagnostics, protect surviving sibling worktrees against `objects/info/alternates` store corruption, harden `reftable/` paused-operation checks, order multi-worktree clean batches borrowers-first, and close the post-backup revalidation gap without requiring Git `--force`.
- **Version:** declares workspace version `0.10.0`, carried over from P26 (`v0.10.0`). Assign a version above `0.10.0` before release (in step with `P27`–`P31` and companion plugin `bitrot-sanitation-skill`).
- Requirements: `FR-DEL-3`, `FR-DEL-3a`, `FR-DEL-4`, `FR-DEL-5`, `FR-DEL-9`; design §6.2, §9.0 (`D-F`, `D-G`, `D-H`), §9.1, §9.2, §9.6, §9.7, §14, §15.
- **Owner decisions (2026-12-15 — Locked):**
  - **D-F (`FR-DEL-3`/`FR-DEL-3a` departure):** Convert eligible gitignored nested/bare repositories (and their initialized nested submodules) inside a live `worktree` plan into a named, overridable sanity refusal **`BROT506:ignored-repository`** (`never_overridable = false`, `selects_force = false`, `risk_class = soft-risk`). Also add **`BROT506:nested-repository`** (`never_overridable = false`, `selects_force = false`, `risk_class = soft-risk`) ONLY for `directory` plans when the nested repository lies strictly below the directory root, the delete mode is reversible (`quarantine` or `trash`; `--mode hard` stays hard `BROT505`), and zero hazards or surviving `alternates` borrowers exist. All hazards remain hard **`BROT505`**.
  - **D-G (Agent authorization):** Allow standard `--force-agent --override <key> --reason "..."` (and human TTY `--force --override <key>`) for both new `BROT506` keys, recording the exact approved nested repository inventory in the plan, `--dry-run`, JSON, confirmation prompt, and `override` action log.
  - **D-H (`alternates` search boundary):** Scan sibling worktrees (`git worktree list` entries and brot-registered peers of the outer repository) for `objects/info/alternates` pointing into any repository being deleted; refuse with hard `BROT505` naming surviving borrowers, and document the exact search boundary in `docs/design.md` §9.6.
- **Included P25 expansions & Phase 2 integrations:**
  - Hardened `reftable/` pseudo-ref check (`CHERRY_PICK_HEAD`, `REVERT_HEAD`, `MERGE_AUTOSTASH`) via `BoundedGit` (`-c core.hooksPath=/dev/null`, `GIT_NO_LAZY_FETCH=1`, `GIT_OPTIONAL_LOCKS=0`), failing closed to hard `BROT505` if paused or if `git` errors.
  - Dependency-aware batch ordering for multi-worktree `brot object clean` invocations (including `P22` `clean.policy = "confirm-batch"`): inspect the `alternates` graph and topologically sort borrowers before providers, showing the planned order in `--dry-run`/confirmation while still running each object's live Stage 6 / Step 10b check after predecessors finish.
  - Appends `"ignored-nested-repositories"` to `CAPABILITIES` in `brot --version -o json` (`P21`), classifies both new `BROT506` keys as `soft-risk` (`P22`), and integrates cleanly with `P23`/`P28` default worktree `archive` mode (discarding any captured archive on post-backup `BROT509`).

**Out of Scope**
- Optional user/system-only `[clean] auto-clear-ignored-repositories-under = [...]` prefix allowlist (deferred follow-up to `P22`; never allowed in project `.brot/brot_config.toml`).
- Wildcard/glob `deny.unprotect` entries (rejected to preserve §13's exact-lifting invariant).
- Dynamic filesystem repository-root scanning inside `brot hook <h> pre-tool` (`P24` keeps static/configured deny prefixes only to preserve `< 100 ms` p95 latency).

### Tests & Tasks
- [x] [P25-TS01] Refusal key catalog and override gate tests (`crates/core/src/clean/model.rs`, `crates/core/src/clean/overrides.rs`): 20 total keys, 8 never-overridable, 2 `selects_force` (`dirty-tree`, `submodules`); `BROT506:ignored-repository` and `BROT506:nested-repository` classify as `soft-risk`, require `--force` or `--force-agent --reason`, and select no Git `--force`
- [x] [P25-TS02] Typed & grouped Stage 6d denial tests (`crates/core/src/clean/deny.rs`, `crates/core/src/clean/sanity.rs`): collects all independent denials, collapses `.git/**` descendants onto owning repo root while preserving independent `deny.prefixes`/mounts/project `.brot`/`.brot-quarantine-*` inside ignored repos, caps display at 20 + `"and N more"`, emits category-specific hints (never `--force-agent` on `BROT505`), includes structured JSON `details`, and folds `.GIT` file names ASCII case-insensitively (`sanity.rs` latent bug fix)
- [x] [P25-TS03] Lossless ignore-path matching & nested repository hazard tests (`crates/core/src/clean/git/worktree_checks/tests.rs`, `crates/core/src/clean/git/nested.rs`, `crates/core/src/clean/sanity.rs`): raw-byte `git status --porcelain=v2 -z` parsing fails closed on invalid UTF-8/`U+FFFD`; component-wise exact-case ignore ancestor matching; recursive nested submodule discovery (`<repo>/.git/modules/...`); hard `BROT505` on non-ignored repos, root-level directory repos, `--mode hard` directory repos, stale-entry worktrees, nested linked worktrees, `--separate-git-dir`, non-empty `worktrees/`, paused operation markers, paused/erroring `reftable/` pseudo-refs, unaccounted `.git/modules/`, and surviving sibling `objects/info/alternates` borrowers
- [x] [P25-TS04] Reversible `directory` nested repository tests (`crates/core/src/clean/sanity.rs`, `tests/p05/clean_sanity.rs`, `tests/p05/p05_e2e.rs`): strictly nested clean checkout/bare repos raise `BROT506:nested-repository` under `quarantine`/`trash` (cleared with `--override BROT506:nested-repository`), while root-is-repo, `--mode hard`, `--separate-git-dir`, hazards, and surviving borrowers stay hard `BROT505`
- [x] [P25-TS05] Execution-time & post-backup revalidation tests (`crates/core/tests/integration/clean_replan.rs`): post-plan and post-backup (`Checkpoint::AfterRefTransaction`) mutations with `force == false` (new nested repo hazard, `.gitignore` mutation, surviving sibling acquiring `alternates`) release the claim with `BROT509`; `override` action `detail` records `nested_repositories`
- [x] [P25-TS06] Multi-worktree borrower-first batch ordering tests (`crates/core/src/clean/git/nested.rs`, `crates/core/tests/integration/clean_replan.rs`): topological sort orders borrowers before providers in `--dry-run`, real runs, and `clean.policy = "confirm-batch"`; failed borrower still blocks provider with `BROT505`/`BROT509`; cycles fail closed; external non-batch borrowers still block provider
- [x] [P25-TS07] Real-git binary E2E tests (`tests/p05/p05_e2e.rs`, `slow` class): SwiftPM-shaped fixture (`git clone --mirror` + `git clone --shared` + nested submodule + 3 worktrees sharing `alternates`) verifies provider-first single clean refuses `BROT505` naming borrowers, batch clean reorders and succeeds in default `archive` mode without Git `--force`, companion branches then clean, and real `reftable/` clean vs paused fixtures behave accurately
- [x] [P25-T01] Update `docs/design.md` (`D-F`/`D-G`/`D-H`, §6.2, §9.1, §9.2, §9.6, §9.7, §14, §15), `PROJECTS.md` (`P25`), and `docs/plans/2026-12-04-brot-completion-chain-handoff.md`
- [x] [P25-T02] Implement typed `DenialKind`, grouped Stage 6d reporting, category-specific hints, structured JSON `ErrorDetails`, and `.git` ASCII case-folding (`crates/core/src/error.rs`, `crates/core/src/clean/deny.rs`, `crates/core/src/clean/sanity.rs`, `crates/cli/src/lib.rs`, `crates/core/src/service/clean.rs`)
- [x] [P25-T03] Implement lossless raw-byte `git status --porcelain=v2 -z` ignore parsing and recursive nested-repository, submodule, hardened `reftable/`, and sibling `alternates` engine (`crates/core/src/clean/git/worktree_checks.rs`, `crates/core/src/clean/git/nested.rs`, `crates/core/src/clean/git/removal.rs`)
- [x] [P25-T04] Add `BROT506:ignored-repository` and `BROT506:nested-repository` refusal keys, `"ignored-nested-repositories"` capability, structured plan/dry-run/prompt/override-log inventory rendering, and borrower-first topological batch ordering including `confirm-batch` (`crates/core/src/clean/model.rs`, `crates/core/src/clean/overrides.rs`, `crates/core/src/clean/plan_view.rs`, `crates/core/src/service/clean.rs`, `crates/core/src/service/clean/pipeline.rs`, `crates/cli/src/clean.rs`, `crates/cli/src/lib.rs`)
- [x] [P25-T05] Close Step 10b and post-backup revalidation gaps for `IgnoredRepository` / `NestedRepository` without requiring `--force` (`crates/core/src/service/clean/host.rs`, `crates/core/src/clean/effects/worktree.rs`)
- [x] [P25-T06] Rebase onto `origin/main` (`P21`–`P31`), verify `make check`, `just all`, `just test-slow`, and read-only `--dry-run` against live SwiftPM worktree fixtures
- [x] Regression Test Status: `make check`, `just all`, `just test-slow`, and read-only `--dry-run` against live SwiftPM multi-worktree fixtures all green.

### Automated Verification
- `make check`, `just all`, and `just test-slow` pass with 0 warnings and all snapshots green

### Manual Verification
- Read-only `--dry-run` verification against SwiftPM multi-worktree fixtures sharing `objects/info/alternates` (single provider refuses `BROT505` naming borrowers; borrowers report `BROT506:ignored-repository`; multi-worktree batch reorders borrowers first)

---

## [x] Project P26: CLI usability fixes and plugin sync (v0.10.0)
**Goal/Requirement**: fix the findings of the 2026-12-17 CLI usability review (`docs/reviews/2026-12-17-cli-usability-review.md`) without changing any exit code, and ship the companion plugin in step. Plan: `docs/plans/2026-12-17-p26-cli-usability.md`.
- Usage errors keep clap's suggestion, valid values, and the failing subcommand's help path (F1).
- One clean refusal names every stage-3 gate (F2); a vanished file or directory gets an honest message with no rerun advice (F3, option C).
- Registration notes a path that does not exist yet (F4); the needs-validation list has a heading and a source-based label (F5).
- Plan effect lines in plain language (F6); unattributed hints name the live-session route (F7).
- `doctor` reports hooks with no database (F8) and words a creation as a creation (F9).
- Companion plugin `bitrot-sanitation-skill` v0.3.0: supported range `>=0.9.0, <0.11.0`, `BROT502` guidance by message (F10), released before the brot PR merges.

**Out of Scope**
- `already-gone` exit 0 for a vanished target (deferred; requirements in the plan's Deferred section).
- Any exit-code change, any new command or flag.

### Tests & Tasks
- [x] [P26-T01] Usage errors keep clap's guidance (F1)
- [x] [P26-T02] One refusal names every clean gate (F2)
- [x] [P26-T03] A vanished file or directory gets an honest message (F3)
- [x] [P26-T04] Note an absent path at registration; hook path stays silent (F4)
- [x] [P26-T05] Validation list heading and source-based label (F5)
- [x] [P26-T06] Plain-language effect lines (F6)
- [x] [P26-T07] Unattributed hints name a live session (F7)
- [x] [P26-T08] Fresh-machine `doctor` shows the hook report (F8)
- [x] [P26-T09] `doctor --fix` words a creation as a creation (F9)
- [x] [P26-T10] Docs, `CONFORMANCE.md`, version `0.10.0`
- [x] [P26-T11] Companion plugin v0.3.0 (separate repo; released 2026-12-17, tag `v0.3.0`; brot `v0.10.0` tagged on the PR #49 merge)
- [x] Regression Test Status (`just all`: 1272 passed on the merged head; slow suite 144 passed before the PR review fixes, with `PATH=/usr/bin:$PATH`)

### Deliverable
```sh
brot object regster x            # error … did you mean 'register'? / hint: run 'brot object --help'
brot object clean <vanished-id>  # … recorded as gone; there is nothing left to clean
brot doctor                      # on a new machine: still lists hooks per harness
```

### Automated Verification
- `make check`, `just all`, and `just test-slow` pass; plugin `just all` passes

### Manual Verification
- Fresh-database run of `brot doctor`, a typo'd subcommand, and a vanished-file clean in a scratch `BROT_DB`
- Both upgrade orders: plugin 0.3.0 with brot 0.9.0, and brot 0.10.0 with plugin 0.2.0

---

## [x] Project P17: Interactive and Codex-only hook captures (v0.8.4)
**Goal/Requirement**: replace the documented-only payloads with captured ones, so the adapters are checked against what each harness really sends. Moved from P04-TS01 (owner decision 2026-11-23).
- Codex subagent (`SubagentStart`, `SubagentStop`) and compaction (`PostCompact`) payloads; they are still in `tests/fixtures/hooks/codex/documented/`.
- The interactive-only events (`/clear`, compaction, resume, fork) for all four harnesses. (The first version of this entry said Claude Code's were already captured; they were not, and P17 captured them.)

**Out of Scope**
- Adapter changes beyond what a capture shows to be wrong.

### Tests & Tasks
- [x] [P17-TS01] Capture the Codex subagent and compaction events; move them out of `codex/documented/`
      Captured 2026-11-23, codex-cli 0.171.0, headless (`codex exec`, compaction forced with `model_auto_compact_token_limit`). `session_id` is the parent and `agent_id` the child, so brot now links Codex subagents (the E7 exception is removed).
- [x] [P17-TS02] Capture `/clear`, compaction, resume and fork for Codex, Muse and OpenCode in interactive sessions (owner steps; commands in `docs/research/p04-hook-payloads.md` and `tests/fixtures/hooks/codex/README.md`)
      Done headless 2026-11-23: Codex compaction, resume and fork (`codex exec resume`, `codex exec fork`); OpenCode resume and fork (`opencode run --session`, `--fork`; shapes match existing fixtures). Muse resume was already captured (`echo-provider/SessionStart.resume.json`). Claude Code, all four, headless (`claude -p` with `--resume`, `--fork-session`, and `/compact` or `/clear` as the prompt). Still open, interactive only: `/clear` on Codex, Muse and OpenCode, and Muse compaction and fork. A headless `/clear` or `/compact` prompt was tried on each and treated as plain text.
      Captured 2026-11-26 in interactive sessions driven through Rex (`~/brot-p17-capture/p17.sh`): Codex `/clear`; Muse `/compact`, `/clear` and `/fork`; OpenCode `/clear`. Every P17 event is now captured. Finding: only Claude Code ends the old session with reason `clear`, so the same-process `/clear` link stays Claude Code only (follow-up decision).
- [x] [P17-T01] Update the adapters, snapshots and `docs/hook-contract.md` for any disagreement found
      One disagreement: Codex subagents were recorded without a link; they now link parent `spawned` child. Snapshot and contract updated.

## [x] Project P16: `doctor` reads Codex plugin hooks (v0.8.3)
**Goal/Requirement**: `brot doctor` reports a brot hook that a Codex plugin declares. Before this, it read only `~/.codex/hooks.json` and `config.toml` `[hooks]`, so the brot plugin's Codex hooks fired but showed as `not-declared` (found in the T4 live check, 2026-11-22).
- Read each plugin `config.toml` lists under `[plugins."<plugin>@<marketplace>"]`, from Codex's cache, following the manifest `hooks` entry (else `hooks/hooks.json`).
- Trust per plugin file from `[hooks.state."<plugin>@<marketplace>:<file>:…"]`; disabled means not trusted.
- Document that parallel Codex shell commands fire hooks once each (the live check's apparent "double firing").

**Out of Scope**
- Inline hook objects in a Codex manifest.
- Computing Codex's trust hash.

### Tests & Tasks
- [x] [P16-TS01] A manifest `hooks` path is read; source carries plugin, version and events; no trust recorded means not trusted
- [x] [P16-TS02] No manifest `hooks` reads `hooks/hooks.json`; recorded trust is unknown
- [x] [P16-TS03] A disabled plugin is not trusted; a cached plugin `config.toml` does not list is ignored
- [x] [P16-TS04] A manifest path that leaves the plugin root is not read
- [x] [P16-T01] `codex_plugins` in `src/harness_config.rs`; contract §8 and design updated
- [x] [P16-T02] Validated against the real `~/.codex`: `codex` declared from `brot@bitrot-sanitation-skill` 0.1.0, seven events, not trusted
- [x] [P16-T03] Release v0.8.3: tag on `a38e369`; `~/.cargo/bin/brot` reinstalled; `doctor` shows Codex, Muse and OpenCode declared and firing
- [x] Regression Test Status: `make check`, `just all` green

## [x] Project P14: P05 follow-ups (v0.8.0)
**Goal/Requirement**: Close what the P05 build and its code reviews (two full passes by two independent reviewers and two confirmation passes, 2026-11-14) left open. None of it could delete data the caller did not agree to lose: the reviewers found no such path in the merged code.
- **Owner decisions (2026-11-15):**
  - The `.brot` rule: only the project config directory brot loaded is protected, that is, the `.brot/` directory whose `brot_config.toml` the run discovered and read. Every other directory named `.brot` is ordinary. The config files of every layer and brot's data and database directories stay protected; the comparison still ignores ASCII case.
  - Claim recovery is machine-wide: `doctor --fix` without `--object` recovers every `cleaning` and `quarantined` object on the machine, whatever the caller's scope, and still acts only when the object's lock is free. `--assume-lost` keeps its own rules.
  - P10, P11 and P12 are retired: P05 already handles each case safely. P13 stays as it is.

**Out of Scope**
- The deferred parts of P05: P10, P11 and P12, retired.

### Tests & Tasks
- [x] [P14-T00] Scope this project with the owner: answer the two questions, pick the items to build
      As built: the owner's decisions of 2026-11-15 above; the coordinator scoped the items below
- [x] [P14-T01] The `.brot` rule: protect only the project `.brot/` directory the run loaded (`98577d3`)
      As built: the component rule is gone from `clean/deny.rs`; `src/main.rs` makes the configuration load's own `config::project_file` lookup and `clean_env` adds that file's `.brot/` to `CleanEnv.config_paths`, a prefix entry (case folded, never lifted by `deny.unprotect`). Tests: `ts03_built_in_entries_refuse`, `ts03_deny_entries_refuse_roots_and_entries` (a loaded `.BROT` at another case still refuses), `the_clean_env_names_the_resolved_paths`, and through the binary `p14_a_worktree_that_checks_in_dot_brot_is_cleaned_unless_its_config_was_loaded` (slow class). Mutations: dropping the project directory from `config_paths`, restoring the component rule, and dropping the case fold each fail them (design §9.1 "As built (P05)", stage 6)
- [x] [P14-T02] Machine-wide claim recovery (`e13f653`, `84d114f`)
      As built: `doctor` gathers every `cleaning` and `quarantined` object of the store when no `--object` is given (`--type` still narrows it); report-only lists the same set; the no-cleaning line says that a plain `brot doctor --fix` recovers from any session; hints keep `brot doctor --fix --object <id>`, which still works. Tests: `claim_recovery_is_machine_wide_whatever_the_scope`, `machine_wide_recovery_leaves_a_claim_whose_lock_is_held`, `machine_wide_recovery_is_narrowed_by_type` (core) and `ts10_recovery_is_machine_wide_whatever_the_doctor_scope` (`tests/p05_crash.rs`, slow, replacing the test that pinned the scoped rule). Mutations: reading the scoped rows again fails the first; deciding as if the lock were free fails the second; dropping the `--type` filter fails the third (design §8.3 "As built (P05)")
- [x] [P14-T03] Retire P10, P11 and P12 (`3c169eb`, `c9fff1d`)
      As built: each header is `[-]` with its reason; design §9.7's deferral table says "retired (owner decision 2026-11-15)"
- [x] [P14-T04] Remove `git::worktree_listed` and its two tests (`bb0a240`, `112398e`)
      As built: the function and its `NoFs` port are gone; the `ref_exists` half of the core test stays, and the slow M1 test keeps its `worktree_listing` assertions
- [x] [P14-T05] `full_ref` refuses a name that is not a valid git ref name, with `BROT201` (`050cf18`)
      As built: the full ref is checked against the `git check-ref-format` rules (an empty component, a trailing `.`, `..`, `@{`, a control character or one of ` ~^:?*[\`, a component that starts with `.` or ends with `.lock`); `#` stays valid. Stored rows are not touched, but step 2a of a clean re-canonicalizes the stored locator, so a stored branch with such a name now refuses with `BROT502` ("cannot be confirmed") and writes nothing; git cannot create such a branch, so nothing is lost. Tests: `branch_names_follow_git_check_ref_format`, whose every answer is git 2.54's (`refs/heads//r/.git#refs/heads/topic` and names with `:` included), and `a_stored_branch_whose_name_is_no_valid_ref_refuses_at_step_2a`. Mutations: removing each of the seven rules fails the first; disabling the check fails the second
- [x] [P14-T06] The hook's per-candidate skip (`1ec50ab`, `bc817ab`)
      As built: a type contradiction (`BROT201`) or a `BROT508` on one candidate drops only that candidate; the event is `ok`, its session and its other candidates are recorded, and `hook.log` gets the code and a count, never a path. A path the type check cannot read and every other error still fail the event. Tests: `a_directory_written_as_a_file_drops_only_that_candidate`, `a_candidate_being_cleaned_drops_only_that_candidate` (`tests/hook_dispatch.rs`); the P05 cells `ts09_a_hook_registration_inside_a_cleaning_root_records_nothing` and `ts16_hook_registrations_of_a_cleaning_object_are_not_recorded` now expect `ok` and the session. Mutations: removing either skip fails its test (design §9.4)
- [x] [P14-T07] R4-N2: `doctor --fix` reports `fixed` and logs `doctor-fix` only for its own change (`eee2a58`)
      As built: `fix_one` compares the status with the one read inside its transaction; `orphaned` counts when this run's liveness write flagged it or the write changed it; the row's `from` is the status read inside the transaction. Test: `a_status_written_meanwhile_by_another_process_is_not_reported_fixed` (a harness-config port that writes `gone` between the run's read and its transaction). Mutations: comparing with the start-of-run status fails it; dropping the flagged term fails both store contract tests
- [x] [P14-T08] "an unattributed caller" in the trust refusals (`acdb73d`)
      As built: `Source::article`; the validate, session-link and prune refusals, and the P06 import refusal, which had the same fault (and "a agent caller" for a link). Tests: `each_source_takes_its_article` and message assertions in the four refusal tests; restoring "a {}" fails the prune test
- [x] [P14-TS01] A fixture pins the order of the tests in `deny::classify_git_file` (`45b8cb6`)
      As built: in `ts03_linked_worktree_detection`, a linked worktree of a submodule's repository (its git directory under `modules/<sub>/worktrees/<name>` with `commondir`, the layout real git 2.54 makes) stays a linked worktree. Mutation: moving the `commondir` test after the `modules/` walk fails it
- [x] [P14-TS02] An uncertain backup-ref transaction of a worktree and of a stale entry, at the fake level (`13634d9`)
      As built: git commits the backup refs and then fails unreadably; the clean releases with `BROT103`, runs no `git worktree remove`, and the stray backup ref stays at the planned commit (`an_uncertain_backup_ref_transaction_of_a_live_worktree_releases`, `…_of_a_stale_entry_releases`). Mutation: treating `Uncertain` as committed fails both
- [x] [P14-TS03] Contract case C6 for `cloud` through the binary (`d419090`)
      As built: `c6_cloud_has_no_refusal_to_clear_and_a_never_overridable_key_is_a_usage_error` (`tests/cli_cloud.rs`): another type's overridable key is listed as unused and the delete command is printed; a never-overridable key is `BROT201`, exit 2, nothing written. Mutations: removing the never-overridable gate, or the unused-override line, fails it
- [x] [P14-TS04] Through the binary, the no-tracking-ref refusal of a remote branch (`8306707`)
      As built: `p14_a_remote_branch_without_its_tracking_ref_refuses_with_brot502` (`tests/p05_e2e.rs`, slow): `BROT502`, exit 5, nothing run, pushed or written. Stage 2 refuses (existence unknown), so the plan's own refusal with its `git fetch` command is not reached: the message names no fetch command, which design §6.2 and P05-TS30 promise. Mutation: dropping the stage-2 guard reaches the plan's refusal instead and fails the test
- [x] [P14-T12] Review round 3 of P14: the findings M1, m1 to m9 and the coordinator's three loose ends (`8fc3746` to `2c92a70`)
      As built: the configuration load records the files it used in `Config::sources` (system files, the `--config` / `BROT_CONFIG` file resolved against the working directory, the project file of its one lookup), and `DenyList::build` protects those, so a `--config` file inside a directory object refuses with `BROT505` and a relative `BROT_CONFIG` no longer fails every clean with `BROT000` (M1, m1, m3; `8fc3746`); a non-slow binary test of the project-file wiring (m8; `a5e47ed`); a refusal on the run's own project `.brot/` says so and hints `run it from outside this project directory (its .brot/ is this run's project config)` (loose end 1; `9ab12cd`); stage 2b of a remote branch with no tracking ref gives the `git -C <repo> fetch …` hint of stage 5, quoted by `cloud::display_command` (loose end 2; `5045679`); `doctor --fix` reports a blocker change only for what `record_timed` wrote (m5; `907ab2f`); a plan note for a walked `.brot/brot_config.toml` the run did not load, in the dry run and the stage-9 prompt (m2; `8932240`); `type_checked` tests for two candidates (a contradiction kept apart; `BROT101` fails the event) and a file-write event that `BROT101` fails (m7; `67f94ce`, `2327d10`); design §9.1 stage 6, the `.brot` rule and §13 (m9, M1; `5fa0308`, `60621d1`), §9.7's lock-test limit (m4; `0b78a5b`), §8.3's `--type` and claim groups (m6; `d3cc56a`), §6.2's fetch hint (`258fc4c`), and P10, P11 and P12 marked retired in §6.2, §9.5, D-C, §17 and V11 to V15 (loose end 3; `c3ff6b4`, `5eb5f07`). Each fix was proven by mutation: with the guard removed, its test fails
- [-] [P14-T09] Computing `ready` in `doctor`
      Decided not to do: it would run every type check, the git history walk included, for every object on every run
- [-] [P14-T10] A read-only mode of the quarantine sweep for report-only `doctor`
      Decided not to do: a refactor with no behaviour change
- [-] [P14-T11] Detecting a work tree set through `core.worktree`
      Decided not to do: a documented limit (design §9.6), and such a `directory` object is quarantined by default, so `object restore` brings it back
- [-] [P14-TS05] The remaining missing lines of the P05 tests
      Decided not to do here: they stay recorded on the P05 entries marked `[~]`. This includes the through-binary lines the P14 idea listed that no task above builds: a kill between a capture and its verification; the fetch-then-print and already-deleted flows of a remote branch, `mark-cleaned` in a `--single-branch` clone and the stage-3 gates on one; `--mode` on a worktree, branch or PR; a human `--force` at a TTY; "evidence unavailable" by an unmounted volume. The R3-M1 tests through the binary stay in the slow class
- [x] Regression Test Status
      2026-11-15, macOS arm64, load average 25 to 100: `make check`; `just all` (1150 tests, on the final head); `just test-slow` (139 tests), run three times with no fully green run: the first failed on the scoped-recovery test this project replaced (`ts10_recovery_is_machine_wide_whatever_the_doctor_scope`), the second only on `ts12_concurrent_parent_and_child_cleans_let_one_claim_through` (timed out at a load average near 31; it passed 3 of 3 alone and in the third run), the third only on the hook latency benchmark (load average near 100; it passed alone); `just msrv`; the Linux cross-check

### Deliverable
The binary in a sandbox (`$S` is the scratch directory; isolated `HOME`, XDG directories and `BROT_DB`); `proj` and its worktree `proj-fix2` both check in `.brot/brot_config.toml`:
```bash
$ cd $S/proj-fix2 && brot object clean obj_2     # this run loads proj-fix2/.brot
error[BROT505]: $S/proj-fix2/.brot: protected by the deny list ($S/proj-fix2/.brot is the .brot/ directory of this run's project config); no override clears it
hint: run it from outside this project directory (its .brot/ is this run's project config)
$ cd $S/proj && brot object clean obj_2          # this run loads proj/.brot, not the worktree's
obj_2 cleaned
  mode: not applicable
  effect: GitBackupRefs common_dir=$S/proj-fix2 refs=["refs/brot/backup/2/1 -> da4c9610895a3446471168fb6dad87b5ffb1d8d5"]
  …                                              (the removal, the paths with proj-fix2/.brot among them, the backup ref and the undo line)
  note: $S/proj-fix2/.brot/brot_config.toml is a brot project config this run did not load; it will be cleaned with the object
```

### Automated Verification
- `just all` and `just test-slow` pass

### Manual Verification
- None

---

## [x] Project P15: Refuse a worktree whose submodule is paused in an operation (v0.8.1)
**Goal/Requirement**: Close the last known limit of the P05 worktree checks (owner decision 2026-11-15: fix it). A live worktree can have a checked-out submodule whose repository is paused in an operation: a rebase (including a rebase with an autostash, which only `modules/<name>/rebase-merge/autostash` names), a merge, a cherry-pick, a revert, a bisect or the sequencer. Before P15 that worktree raised only the overridable `BROT504:submodules`. Under `--override BROT504:submodules`, `git worktree remove --force` then deleted the paused state and the autostash commit, and the plan listed neither (design §9.6; P05-TS27).
- The operation-in-progress file tests of design §6.2 run on the git directory of every initialized submodule, nested ones included. That git directory is either the `.git` directory inside the submodule or the directory its `.git` file names (`<common-dir>/worktrees/<wt>/modules/<name>`). The walk that finds them is the one the live checks already use (`worktree_checks::submodules`).
- A paused submodule raises `BROT504:operation-in-progress`, which no override clears. It gives one refusal per submodule, at step 4, and the message names the submodule path and the operation.
- The test runs at stage 4 and again in both runs of step 10b (the type check is what step 10b and its repeat inside the worktree effect run).
- `directory` objects (checked, owner-agreed): a primary repository root inside one is refused at step 6d. Only a `deny.unprotect` of that exact root lets the clean through, and then the plan lists the submodules' paused state. The default mode, `quarantine`, can restore that state; `--mode hard` deletes it with the rest of the repository. No type check was added; design §6.2 and §9.6 record this.

**Out of Scope**
- An operation-in-progress test for `directory` objects (above).
- An operation started in a submodule after brot's repeat of step 10b (design §9.6 residual).

### Tests & Tasks
- [x] [P15-TS01] Through the binary, slow class: a worktree with an initialized submodule (and, nested, a submodule inside it), the submodule paused in `git rebase -i --autostash` with a dirty tree via `GIT_SEQUENCE_EDITOR`; `object clean --force-agent --reason x --override BROT504:submodules` refuses with `BROT504:operation-in-progress`, exit 5, naming the submodule and "a rebase with an autostash"; nothing changes; the autostash commit still resolves
      As built: `p15_a_submodule_paused_in_a_rebase_with_autostash_refuses` (`tests/p05_e2e.rs`). The submodule is added from a local path; the test helpers pass `-c protocol.file.allow=always`. Red before the fix: exit 0 (the worktree was removed)
- [x] [P15-TS02] On real git at type level: the same pause raises `[operation-in-progress, submodules]`; under the cleared `submodules` the clean refuses, the entry is unchanged and the autostash resolves
      As built: `p15_a_live_submodule_autostash_refuses_with_operation_in_progress` (`tests/clean_worktree_removal.rs`, slow), which replaces `ts27_a_live_submodule_autostash_is_deleted_unlisted_under_force`. Red before the fix: keys `[submodules]`
- [x] [P15-TS03] Fake level: every operation file in a submodule's git directory; a rebase with an autostash; a nested submodule; a `.git` directory inside the submodule; the worktree's own operation and a submodule's, each as its own refusal at step 4; a submodule paused after the plan (step 10b) and after the backup-ref transaction (the repeat inside the effect) refuse with `BROT509`, and no `git worktree remove` runs
      As built: `p15_*` in `crates/core/src/clean/git/worktree_checks/tests.rs` and in `crates/core/tests/clean_replan.rs`, with the control `p15_the_unpaused_submodule_fixture_cleans_under_force`
- [x] [P15-T01] The guard: `Submodules.git_dirs`, `submodule_git_dir`, `operation_names` and the step-4 refusals in `live_checks` (`crates/core/src/clean/git/worktree_checks.rs`)
      Mutation: with the refusals dropped (`refusals.splice` replaced by a discard), the 8 guard tests fail (6 fake, 2 slow) and the control passes
- [x] [P15-T02] Design §6.2 (the type-table rows for `worktree` and `file`/`directory`, and the "paused" and "Initialized submodules" rows), the §9.2 key row, and §9.6, where the known limit is removed and the directory-object answer is added
- [x] [P15-T03] Version 0.8.1 (workspace version and its internal pins, `crates/cli/Cargo.toml`, `cargo update -w`)
- [x] [P15-T04] Review M1: a submodule repository with linked worktrees of its own (`dddda10`)
      As built: a non-empty `<git-dir>/worktrees/` under any submodule repository of a live worktree stops the check with a `BROT504` error no override clears (`submodule_worktrees`, `linked_worktrees`). The message names each worktree and any operation paused in it, and lists the other refusals. Its hint is `git -C <submodule> worktree remove <path>` for a worktree that is there and `git -C <submodule> worktree prune` for a stale entry, saying that prune also discards any paused operation and autostash recorded in that entry (confirmation n2; mutation: always giving the remove hint fails the fake test). It runs at stage 4 and in both runs of step 10b. Tests: `p15_a_submodule_repository_with_a_linked_worktree_is_an_error` (fake), `p15_a_submodule_worktree_added_after_step_10b_stops_the_repeat` (`crates/core/tests/clean_replan.rs`) and `p15_a_submodule_repository_with_a_paused_linked_worktree_refuses` (`tests/clean_worktree_removal.rs`, slow; the autostash still resolves). Red before the fix: the check passed with `[submodules]`. Mutation: with the walk over submodule repositories skipped, all three fail
- [x] [P15-T05] Review m1: the reftable ref backend keeps `CHERRY_PICK_HEAD`, `REVERT_HEAD` and `MERGE_AUTOSTASH` as refs, not files (`047a8b0`; older than P15)
      As built: `operations` asks `git --git-dir=<dir> show-ref --exists <name>` (exact name; exit 2 is absent) for each in every git directory that has a `reftable/`: the worktree's entry, each submodule repository and each of its worktrees. Any other answer is `BROT103`. Confirmation n1 (`rev-parse` took a branch named `CHERRY_PICK_HEAD` for the pseudo-ref): `p15_a_branch_named_like_a_pseudo_ref_is_no_operation_in_reftable` (slow); going back to `rev-parse` fails it. Tests: `p15_reftable_pseudo_refs_are_asked_of_git` (fake: a submodule, the worktree's own entry, a failing git, no question without `reftable/`) and `p15_a_cherry_pick_paused_in_a_reftable_worktree_refuses` (`tests/clean_worktree.rs`, slow; `git clone --ref-format=reftable`, skipped with a message when this git has no reftable). Red before the fix: only `dirty-tree`. Mutation: never asking git fails both
- [x] [P15-T06] Review m2: design §6.2 and §9.6 corrected for M1 and m1; the hints say "finish, abort or quit it first" (`2f40f3a`)
      Test: `p15_the_worktree_and_its_submodule_each_get_a_refusal_at_step_4` asserts the wording; it failed before the change
- [x] Regression Test Status
      2026-11-15, macOS arm64, on head `3f5eb56`: `make check`; `just all` twice, at load averages 9.7 and 14.6, each `1171 tests run: 1171 passed, 142 skipped` (and five times in a row on `5634dd3`); `just msrv` (1.96); the Linux cross-check `lint-linux.sh`; and a fully green `just test-slow`, started at a load average of 4.88: `Summary [  39.718s] 142 tests run: 142 passed, 1171 skipped`. Earlier slow runs on `5634dd3` failed only on `hook_bench::hook_latency_is_within_budget`, which started at 5-minute load averages near 15 and 10 (p95 101.7 ms against a 100 ms budget); it passed alone (p95 43.7 ms)
      Two tests that timed a freshly written executable were fixed on the way (`2b17817`, `5634dd3`). On this machine the first exec of a new file takes about 0.8 s. That is longer than `command_adapter::the_timeout_kills_the_command_and_its_process_group`'s 500 ms timeout, so that test failed on v0.8.0 too. Under load it also used up most of the hook's 1 s deadline in `cli_hook::a_real_worktree_add_registers_through_the_hook_with_bounded_git_spawns`. Each test now runs its stub once before the timed part, and their assertions are unchanged

### Deliverable
The binary in a sandbox (`$S` is the scratch directory; isolated `HOME`, XDG directories and `BROT_DB`). `proj-fix` and `proj-fix2` are pushed worktrees of `proj` with submodule `lib` initialized. In `proj-fix`, `lib` is paused in `git rebase -i --autostash`. In `proj-fix2`, `lib`'s repository has a linked worktree `libwt`, paused the same way:
```bash
$ brot object clean obj_1 --force-agent --reason x --override BROT504:submodules
error[BROT504]: refused: BROT504:operation-in-progress: the submodule lib of $S/proj-fix is paused in a rebase with an autostash; finish, abort or quit it in lib first; BROT504:submodules: the worktree $S/proj-fix has initialized submodules
exit 5
$ brot object clean obj_2 --force-agent --reason x --override BROT504:submodules
error[BROT504]: refused: BROT504:submodules: a submodule repository of the worktree $S/proj-fix2 has linked worktrees, and `git worktree remove --force` would delete the repository they depend on, so no override clears this: $S/libwt, a worktree of the submodule lib, paused in a rebase with an autostash: remove it with `git -C $S/proj-fix2/lib worktree remove $S/libwt`. Do that first, or remove the worktree with git yourself; BROT504:submodules: the worktree $S/proj-fix2 has initialized submodules
exit 5
$ git -C libwt status | head -1
interactive rebase in progress; onto d76e849
```

### Automated Verification
- `make check`, `just all`, `just test-slow` (fully green) and `just msrv` pass; the Linux cross-check `lint-linux.sh` is clean

---

## [x] Project P06: Cloud resources and check commands (v0.6.0)
**Goal/Requirement**: Cloud objects with printed delete commands and optional user-supplied check commands, under the FR-CLOUD-7 safety rules.
- Requirements: FR-CLOUD-1 to FR-CLOUD-7; FR-OBJ-12 (with check); NFR-2 clause (a).
- Design: §11.
- As built: P06 was built before P05 and then merged onto it (P05 released as `v0.5.0`). `object clean` of a cloud object runs the §9 pipeline and ends in a print-only plan: it prints the delete command, takes no claim, leaves the status unchanged, and runs no check command, in a real run or a dry run (design §9.1 "As built (P06, merged onto P05)", §11).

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
      As built: the clean pipeline is handed no `CommandPort` at all, so no check command can run (structural; `service/cloud/tests.rs` asserts no `check-run` row instead, P06 integration review m5), and in `tests/cli_cloud.rs` neither the delete nor the check stub leaves its marker; status and action log unchanged. Since the merge onto P05 this runs through the pipeline (`clean_of_a_cloud_object_runs_the_pipeline_and_prints_only`), in a dry run too
- [x] [P06-TS05] After a cloud `PrintCommand` plan, the object's final status is not `cleaned`: printing the delete command proves nothing was deleted (design §6.2; Claude review "not assessed")
      As built: the pipeline skips stages 9 and 10 for a print-only plan; the status stays `active` (`clean_of_a_cloud_object_runs_the_pipeline_and_prints_only`, `tests/cli_cloud.rs`)
- [x] [P06-T01] Cloud registration flags (`--provider`, `--account`, `--region`, `--resource-type`, `--resource-id`, `--delete-command`, `--check-command`)
      As built: also `--check-timeout`; commands are JSON argv arrays (§12.1a); a new cloud object needs `--delete-command`; `object update` takes the command flags; `object view` shows them; store primitive `set_commands` in both stores (design §11)
- [x] [P06-T02] `cloud-gone` condition, `doctor` and `mark-cleaned` integration, `check-run` logging
      As built: `CommandPort` passed as `Checks::Run` to on-demand `blocker evaluate`, `doctor --fix` and `mark-cleaned` only; the session-start refresh and a report-only `doctor` run none; in-scope objects only, once per call; each run logged at once; `db import` drops check commands (design §11)
- [x] [P06-T03] Review round (independent review of PR #11: 6 medium, 12 low findings)
      As built: the printed delete command runs exactly the stored argv in sh, bash and zsh, and none is printed for an argument with a control or invisible character (F1); a check program must be an absolute path, a stored relative one never runs, and every `check-run` records `cwd` and `program` (F2); `object clean` and a line before each check run say who set the command, from the action log (F3, F4; limits of the human-only gate stated in design §11); SIGHUP is handled like SIGTERM (exit 129, `BROT903`), an interrupted run is logged once and aborts the operation (F5); the session-start test really starts a refresh (F6); lows F7–F10 and F15–F18 fixed with tests; F11 as designed, F12 documented; F13 and F14 deferred to P09. Round 2: no legitimate operation reads "not recorded" (contract case matrix, both stores), so a check command no action on this machine set (a direct database write, or one matching only an imported action) never runs and is logged as refused (F3); `-q` drops the pre-run notice in all three commands; command lines print only printable ASCII (F14 for command lines, N2, N3); an unattributed re-registration of an existing cloud object is accepted again (N6); a run never started writes no row (N7); an imported setter is reported as imported (N5), recognised by being older than the `import` action and not only by the machine ID inside the export file, which can be edited; a command named again with an unchanged value is logged when nothing on this machine recorded it, so a person can confirm a refused check command; the pseudo-terminal route stays a D-14 limit
- [x] [P06-T04] Merge onto P05 (`main` at `v0.5.0`)
      As built: P06's own `object clean` is gone; the `cloud` type's `plan_clean` prints the stored delete command (`ObjectView.commands`) or refuses with `BROT503` when there is none; the plan view prints every `PrintCommand` with the F1 quoting and shows `set by:`; step 2c leaves `cloud-gone` blockers out and lists them as `not evaluated`, which closes the gap the P05-TS08 line records ("no check command exists before P06"); SIGHUP is a signal like SIGINT and SIGTERM in the pipeline, the prompt, the guarded store and the exit status (`ErrorCode::is_signal`); a `doctor --fix` `gone` from a check command is not read again under the object's lock
- [x] [P06-T05] Integration review round (P06 on P05: 1 major, 7 minor findings)
      As built: M1 (owner decision A): a claiming plan whose `satisfied` `cloud-gone` blocker step 2c did not evaluate refuses with the overridable `BROT503:unevaluated-blocker` unless an evaluation answered it less than 10 minutes ago (`UNEVALUATED_FRESH_FOR`, injected clock; never, unreadable, future, or no-answer evaluations refuse); the hint names `brot blocker evaluate --all` and the override; the real run's report lists not-evaluated blockers. m1: a remote branch's `then:` update-ref line, push directory and fetch hint use `cloud::display_command` quoting and its withholding rule. m2: only a `cloud` object's check command runs. m3: a signal stops step 2c, `doctor`, `blocker evaluate` and a check with its own code (`ForgePort::signal`, `CommandPort::signal`). m4: `BROT_TEST_CHECKPOINT` has `sighup`. m5: vacuous command-port assertions after `object clean` replaced by a comment. m7: SIGHUP named in comments. The command-adapter signal test waits for the stub to start. m6 is P09-T10. The help of `--delete-command` and `--check-command` says an argument vector must not hold a credential
- [x] Regression Test Status
      After the merge onto P05: `make check`, `just all` (1102 tests), `just test-slow` (137 tests; the hook latency benchmark failed only under a load average near 100 and passed alone at load 9), `just msrv` and the Linux cross-check pass

### Deliverable
```bash
$ brot object clean obj_12
obj_12 printed
  mode: not applicable
  run: gcloud run services delete api --project my-proj --region us-central1
  set by: human at 2026-11-14T09:00:00.000Z
  then: brot object mark-cleaned obj_12
```

### Automated Verification
- `just all` passes

### Manual Verification
- [x] Register a real throwaway cloud resource with a check command, delete it by hand, and confirm `mark-cleaned` verifies it is gone. The check command must be a script (absolute path) that wraps the provider tool and exits 1 only when the resource is confirmed absent, never a raw `describe` call
- [x] With the provider login expired (or the network off), run `brot doctor --fix` and confirm the live resource is not marked `gone`: the wrapper must exit something other than 0 or 1, so the result is `unknown`
      Both passed 2026-11-18, macOS arm64, brot v0.8.1, owner run in a throwaway `BROT_DB`, with a stand-in resource: a wrapper script that exits 0 while a `logged-in` file exists, 2 without it (login expired), and 1 once the resource is deleted. `doctor --fix` left the object `active` while the login was expired; `mark-cleaned` then recorded it `[verified gone]`. A real provider resource was not used.

---

## [x] Project P09: P06 review follow-ups (v0.7.0)
**Goal/Requirement**: Close the two P06 review findings that touch code released in `v0.4.1`, left out of the P06 pull request.
- Every fix lands with a test that failed before it

**Out of Scope**
- Changes to who may set or change a delete command, and the pseudo-terminal route past the human-only gate (owner decisions and a D-14 limit, P06 review F3, F4); unrecorded check commands are already refused in P06
- F4 (owner decision, 2026-11-15): an agent may replace a human-set delete command. Kept as built: `set by:` and the earlier-human `note:` line show the change (design §11)
- Exit 1 means gone for a check command (FR-CLOUD-6): kept (owner decision, 2026-11-15)
- An unattributed caller registering a new cloud object stays refused (`BROT402`): a recorded departure from FR-HOOK-5 (design §9.7; owner decision, 2026-11-15)
- `PATH` for check commands stays the caller's (T04 residual, design §11)

### Tests & Tasks
- [x] [P09-T01] The database, its backups and export files are created with mode 0600 (P06 review F13: they hold every check command's argv and up to 4096 bytes of each output stream; `hook.log` is already 0600)
      As built (`3b3d2f9`): the database file is pre-created 0600 before SQLite opens it (`-wal` and `-shm` take its mode), the migration backup is pre-created 0600 before `VACUUM INTO`, and `db export` and a prune's export backup are written through a new 0600 file; an existing file keeps its mode. `tests/p09_followups.rs::the_database_its_backups_and_exports_are_private`; mutation: without the pre-create (db, backup) or the 0600 open (export) it fails with mode 420 (0644)
- [x] [P09-T02] The shared table row writer also replaces the invisible and direction-changing code points U+00AD, U+034F, U+061C, U+115F, U+1160, U+180E, U+200B to U+200F, U+2028, U+2029, U+202A to U+202E, U+2060 to U+2069, U+206A to U+206F, U+3164, U+FE00 to U+FE0F, U+FEFF, U+FFA0 and U+E0000 to U+E0FFF (P06 review F14; P06 command lines already print only printable ASCII)
      As built (`9b3c8c9`): `render::replaced` lists them and `render::safe_text` shows each as `?`. `tests_support::table_output_replaces_invisible_and_direction_changing_code_points`; mutation: with only `is_control` it fails
- [x] [P09-T03] Error and warning lines on stderr replace control characters as table rows do (P06 review F8 on stderr: a `BROT503` message can carry a stored locator's newline and escape sequence)
      As built (`0af8a7f`): the table form of `render_failure` (message and hint) and every `warning:` line (`write_warning`, both `warn` closures in `main`, `refresh::child_may_run`) go through `render::safe_text`; the JSON envelope is unchanged. `tests/p09_followups.rs::an_error_line_on_stderr_replaces_a_stored_newline_and_escape` and two unit tests; mutation: without `safe_text` all three fail
- [x] [P09-T04] Decide whether check commands run with a fixed working directory (P06 review F2 residual: an interpreter's script argument or `/usr/bin/env name` still resolves against the caller's directory and `PATH`)
      Decided (coordinator): fixed to `/`; `PATH` stays the caller's, a documented residual (design §11). As built (`ab34f63`): `SystemProcess` runs in `CHECK_CWD` and records `cwd: "/"`. `tests/p09_followups.rs::a_check_command_runs_in_the_root_directory` (`["/bin/sh","./check.sh"]`, a script in the caller's directory that exits 1, now exits 127 and is unknown); before the fix it read `verified: gone`
- [x] [P09-T05] The forbidden-name scan in `tests/hook_no_commands.rs` also covers `std::process` in the core-side hook modules, and keeps the facade exceptions explicit (P06 review F17)
      As built in P06 (`afc46b2`): `NO_PROCESS` is checked in every hook-path module except `src/hook.rs` and `src/refresh.rs`; adding `use std::process::Command;` to `crates/core/src/service/hook.rs` fails the test (checked in round 2)
- [x] [P09-T06] Find the newest `import` action with a targeted store query; today each `object clean` and each check run reads the whole action log for it (P06 review round 2, coordinator's reading of `Provenance::read`)
      As built (`8c846aa`): `StoreRead::newest_action(kind)` (SQLite `ORDER BY id DESC LIMIT 1`); `Provenance::read` uses it. Review round: migration 5 adds the index `action_log(action, id)`, so the query is a seek even with no import (schema v5; `tests/migrations.rs::a_v4_database_upgrades_to_v5_with_a_backup`). Store contract case `newest_action_is_the_highest_id_of_its_kind`; `cloud::tests::who_set_a_command_never_reads_the_whole_action_log` (an `InMemoryStore` counter of `actions(None)`); before the fix it counted 2 whole-log reads
- [x] [P09-T07] `doctor --fix` and `object mark-cleaned` say on screen when a check command was refused and why; today `doctor --fix` prints `ok` and `mark-cleaned` prints only `[not verifiable]`, and the reason appears only in `doctor -o json`, in `blocker evaluate` and in the stored reason (P06 review round 3)
      As built (`e2bc0f9`): `run_check` returns the refusal; `doctor --fix` adds `note: its check command was refused: <why>` and `mark-cleaned` prints the same note under `[not verifiable]` (JSON `check_refused`). `tests/p09_followups.rs::a_refused_check_command_is_reported_on_screen`; before the fix doctor printed only `ok`
- [x] [P09-T08] No "running the check command" notice when a pending signal cancels the start (P06 review round 3)
      As built (`cc3b95f`): `run_check` asks `CommandPort::signal` before the notice and stops with that code; `FakeCommand::with_pending_signal` models a signal pending before any run. `cloud::tests::no_notice_when_a_pending_signal_cancels_the_start` (mark-cleaned, doctor --fix, blocker evaluate); before the fix it saw three notices
- [x] [P09-T09] Decide what the object's source label shows after `db import`: it still reads `(human)` from imported registration rows, while `set by:` says `imported by …` (P06 review round 3)
      Decided (coordinator): the label reads `imported`, with who imported it. As built (`e41e223`): a registration is local only when a `register` action newer than the newest `import`, written on this machine, names it; `trust` is the highest local trust (`null` when none) and `imported_by` names the importer; the table reads `(imported by agent, session ses_1, at …)`. `cloud::tests::an_imported_object_reads_imported_by_its_importer`, `tests/p09_followups.rs::an_imported_object_is_labelled_imported_by_its_importer`; mutation: treating every registration as local fails both
- [x] [P09-T10] A cloud object wrongly marked `gone` cannot get out (P06 integration review m6): `object clean` refuses it as gone, `object mark-cleaned` refuses it as existing and points to `object clean`, and `doctor` never re-checks `gone` objects
      As built (`d92fa0c`), the rule: `object mark-cleaned` of a `gone` cloud object whose check command answers exists returns it to its computed status (`active`, or `blocked`) in the same write and fails with `BROT503` pointing to `object clean`; no other answer revives it; `object clean`'s refusal of such an object names `mark-cleaned` (design §9.4, §11). `cloud::tests::a_gone_cloud_object_whose_check_says_it_exists_is_active_again`, and through the binary `tests/p09_followups.rs::a_cloud_object_wrongly_marked_gone_gets_out`; mutation: without the revival it fails
- [x] [P09-T11] The `undo:` paste lines of a local-branch and a worktree plan (`clean/git/branch.rs`, `clean/git/removal.rs`) still use `shell_words` quoting, unlike every other paste line (P06 integration review, m1 follow-up)
      As built (`e65b661`): both `undo:` lines are built with `cloud::display_command`; the whole line is withheld (`… (cannot be shown on one line: …)`, naming the backup ref) when any argument is outside printable ASCII. Unit tests `the_undo_line_uses_the_paste_line_quoting` in `branch.rs` and `removal.rs`; mutation: back to `shell_words::join`, both fail
- [x] [P09-T12] `interrupted()` in `src/sqlite.rs` (the busy-wait) still returns `BROT901` for any signal; give it the pending signal's own code (P06 integration review, m3 follow-up)
      As built (`5f28f17`): `sqlite::Cancelled` returns the pending signal's code, and the `migrate.lock` wait ends with it. `tests/sqlite_interrupt.rs::the_migrate_lock_wait_ends_with_the_pending_signals_code`; mutation: a fixed `Interrupted` fails with `Interrupted` != `Terminated`
- [x] [P09-T13] The 10-minute freshness of an unevaluated `cloud-gone` blocker is judged once, at stage 7; a confirmation prompt left open longer can reach stage 10 on a stale answer. Re-check the age in step 10b (P06 confirmation review)
      As built (`8f5a324`): step 10b applies the `UNEVALUATED_FRESH_FOR` rule again at its own time and releases with `BROT509` (naming `BROT503:unevaluated-blocker`) unless stage 7 cleared (and recorded) the key with `--override`; an override stage 7 did not need is not honoured there, so the rerun raises, clears and records it (`8f5a324`, corrected in a follow-up). Review round (T14): this holds per blocker; the override clears only the blockers it recorded `clean::tests::t13_step_10b_refuses_an_answer_that_went_stale_during_the_prompt` (`FixedClock::advance`, 2 minutes at the prompt); before the fix the clean succeeded
- [x] [P09-T14] Review round on the P09 branch: M1, M2 and m1 to m8 fixed, each with a test that fails with its guard removed
      As built: M1 (`0c769a3`) an existing database is never opened for writing to pre-create it (`create_new`, `AlreadyExists` is done), so a 0400 database is listed again (`tests/p09_followups.rs::a_read_only_database_is_still_listed`); M2 (`b96c009`) each stage-9 prompt line goes through `render::safe_text`; m1 (`9c7d30f`) migration 5, index `action_log(action, id)`, schema v5, `newest_action` plan `SCAN action_log` to `SEARCH action_log USING INDEX action_log_action_id (action=?)`; m2 (`c5e7add`) the `doctor --discover` register line uses `cloud::display_command` and `WITHHELD`; m3 (`2c63f94`) negative tests for both revive guards; m4 (`4b3cfd5`) an unattributed revival sets `needs_validation`; m5 (`79b7402`) the `override` action records `unevaluated_blockers` and step 10b re-reads each blocker from the store, refusing for any stale one not in that set; m6 (`e92dafd`) that refusal hints a rerun when the override was given; m7 (`766fd96`) `ts23` retries the lock retake for 2 s, 5 of 10 full `cargo test --workspace` runs failed before, 0 of 10 after; m8 (`acceb37`) design §3.4 trust and the `object_mark_cleaned` doc comment
- [x] [P09-T15] The hint after an unattributed revival names `brot object validate <id>` first (coordinator, from the review round's decision 3)
      Known limits left after P09: a read-only v4 database cannot be opened by 0.7.0 (migration 5 needs a write; every migration so far has had this property); step 10b re-reads only the blockers step 2c skipped (one added during the prompt is caught by the 10a claim's open-blocker refusal); `cli_hook_refresh::a_repeated_opencode_session_created_starts_one_refresh` failed once in 10 full runs, not investigated
- [x] Regression Test Status

### Deliverable
```bash
$ brot --version
brot 0.7.0
$ brot doctor --fix >/dev/null 2>&1
$ stat -f '%Lp' "$BROT_DB"
600
$ cd "$(dirname "$BROT_DB")" && stat -f '%Lp %N' brot.db backups/*
600 brot.db
600 backups/brot-v0-20261115T183515.426Z-46262.db
```

### Automated Verification
- `just all` and `just test-slow` pass

### Manual Verification
- None

---

## [-] Project P13: Muse PR reviews once public (version not assigned)
**Status (owner decision, 2026-11-22):** parked. The repo stays private, so the start condition (public visibility) is not met. Reopen by changing `[-]` back to `[ ]` if the repo goes public; the tasks below are kept as written for that.
**Goal/Requirement**: Install Muse Spark PR reviews via muse-github-setup once the repo is public.
- **Start condition: the repository is public.** Check with `gh api repos/smorinlabs/bitrot-sanitation --jq .visibility`. Until it returns `public`, do not start: the chosen model tier lets Meta train on every diff it is sent. The owner decided this on 2026-11-14, after a T8 install was stopped because the repo was private.
- Owner decision (2026-11-18): the repository stays private for now, so P13 does not start. Revisit only when the owner makes it public.
- Skill: `muse-github-setup` (source `smorinlabs-skills/plugins/muse-github/skills/muse-github-setup`), driven by `~/c/prompts/T8-muse-review-installs.md` with "Target repo: smorinlabs/bitrot-sanitation only".
- Owner decisions (2026-11-14):
  - Model: the default `muse-spark-1.3-contributor` once public (no `--model` flag).
  - Scope: automatic PR reviews **and** the manual fix workflow (`--with-fixes`).
  - Code owner: `@smorin` (`--codeowner @smorin`).
- Precedent reused from `smorinlabs/lost-sessions` (installed 2026-11-14): the org has no teams, so the execution policy actor is the `User` `smorin` (id 124719), never a repository role (lost-sessions policy 13975). The members check uses the org App `muse-ci-members-smorinlabs`. Its token is minted with `owner: smorinlabs`, so the App's repository selection does not matter.
- State checked on 2026-11-14 (re-check at start; it goes stale):
  - Visibility `private`; org plan `team`; default branch `main`.
  - Writers: only `smorin` (admin). The org's 3 outside collaborators have no access to this repo.
  - `rules/branches/main`: org ruleset `19331474` (deletion, non_fast_forward, pull_request with 0 approvals, admin bypass).
  - No Actions secrets, variables, or execution policies. No existing `MUSE_CI_ENABLED` consumers.
  - Installer plan (review only): 8 new files, no conflicts. It creates `AGENTS.md`, `opencode.json` and `.github/CODEOWNERS`, which do not exist yet.
  - Rust repo: there are no Python lint hooks and no bun or commitlint hooks, so the ruff exclusion and `bun install` steps do not apply.
- Gotcha log for this repo: `~/c/prompts/T8-output/muse-skill-gotchas.md`, section `smorinlabs/bitrot-sanitation` (G15–G18; fixes merged in smorinlabs-skills PRs #114 and #115).

**Out of Scope**
- Any Muse install while the repository is private.
- Merging or approving a PR that the fix workflow creates.
- Comment-triggered `/oc` commands, issue triage, and other OpenCode features outside the two templates.

### Tests & Tasks
- [ ] [P13-TS01] Before any change, re-read the state listed above. The start condition holds. Workflow writers are still trusted org members only, and no open PR changes `.github/workflows/`. Record any difference.
- [ ] [P13-T01] In a worktree from `origin/main`, run `install.py <worktree> --organization smorinlabs --codeowner @smorin --with-fixes`, review the plan, then `--apply`. Run `actionlint` and `just all`. Keep `.github/scripts/muse_ci.py` byte-identical to the template.
- [x] [P13-T02] The `.env` fixture clash is resolved upstream. The old helper treated any filename containing `.env` as a credential, so this repo's 89 `*.env.json` fixtures made fix preparation always refuse, and a review refused any PR that touched one. smorinlabs-skills PR #115 (merged as `80646c4`, 2026-11-14) narrowed `sensitive()` to dotenv names (`.env`, `.env.*`, `*.env`, `*.env.*`) and exempts JSON/YAML/TOML/snapshot data files; it flags none of this repo's 377 tracked files. The fix model still cannot read or edit those fixtures (`fix.json` denies `*.env*`). No rename is needed. At start, still review the remaining secret-file conventions (P13-TS01).
- [ ] [P13-T03] Open the setup PR and merge it with a merge commit. Keep `MUSE_CI_ENABLED` unset.
- [ ] [P13-T04] Secrets: `META_MUSE_CI_API_KEY` (via `repo-secrets --app muse-ci`, `--dry-run` first), plus `MUSE_CI_MEMBERS_APP_CLIENT_ID` and `MUSE_CI_MEMBERS_APP_PRIVATE_KEY` (via `repo-secrets --app muse-ci-members`, after the merge). Read back names only.
- [ ] [P13-T05] Create two active repository execution policies for the `User` 124719. One covers `.github/workflows/opencode-pr-review.yml` with `pull_request` only. The other covers `.github/workflows/opencode-fix-pr.yml` with `workflow_dispatch` only. Record both policy IDs and the read-back.
- [ ] [P13-T06] Enable the repository setting that lets GitHub Actions create pull requests; the fix workflow needs it.
- [ ] [P13-T07] Set `MUSE_CI_ENABLED=true`.
- [ ] [P13-TS02] Live review: on a small same-repo test PR, the review run succeeds and its comment names the PR head SHA. Close the test PR unmerged.
- [ ] [P13-TS03] Live fix: one `workflow_dispatch` run of the fix workflow creates an `opencode/dispatch-...` branch and PR. Record the PR's check state, then close it unmerged.
- [ ] [P13-T08] Add the result to the T8 gotcha log, with any new skill gotchas.
- [ ] Regression Test Status

### Deliverable
A Muse review comment on a test PR whose first line is `Reviewed commit: <head SHA>`, and one fix PR created by `opencode-fix-pr.yml`, both closed unmerged.

### Automated Verification
- `actionlint` passes on both rendered workflows
- `just all` passes on the setup PR

### Manual Verification
- The review and fix runs, their comments or PRs, and both policy IDs are recorded, each as a separate status: authored, installed, live review verified, live fix verified

---

## [x] Project P27: Open-PR refusal gate (`BROT504:pr-open`) (version not assigned)
**Goal/Requirement**: Check whether a pull request is already merged or closed before cleaning, and require an explicit manual override before `brot` closes an open PR (owner decisions, 2026-12-17). Numbered after in-flight `P25` (`feat/p25-ignored-nested-repos`) and `P26` (`feat/p26-cli-usability`, PR #49).
- **Depends on:** none (first in the `P27`–`P31` cleanup-ergonomics chain).
- **Version:** the `feat/p27-pr-open-gate` branch declares workspace version `0.10.0`, carried over from P26, which shipped as `v0.10.0` on 2026-12-17. Assign a version above `0.10.0` before release.
- **Behavior:**
  - `pr` pre-clean check (`crates/core/src/clean/forge.rs`) queries live PR state via `ForgeEffects::pr_info` (exposed on `CheckPorts.forge`, keeping `canonicalize`/`locate` local-only).
  - **`Merged` or `Closed` PR:** passes with `low` risk, plans `MarkOnly` (no GitHub mutation), and marks the object `cleaned`.
  - **`Open` PR:** raises an overridable `soft-risk` refusal `BROT504:pr-open` so neither a user nor an agent under `[clean] policy = "auto"` closes a live PR accidentally.
  - When explicitly overridden (`--force --override BROT504:pr-open`, or `--force-agent --override BROT504:pr-open --reason "…"`), `close` mode closes the PR via `gh pr close` while preserving its remote head branch (`preserved_branch`, never `--delete-branch`), and remains `soft-risk` under `[clean] policy = "auto-low-risk"`.
  - Stage 2 (`check`) and stage 5 (`plan_clean`) share one `pr_info` read per planned PR via a plan-scoped cache so `--dry-run` and refused runs make one `gh pr view` call and cannot disagree; step 10b always reads live state directly from `ForgeEffects` so a PR reopened before execution refuses `BROT509` and releases the claim.

**Out of Scope**
- Deleting remote head branches during PR cleanup (handled by `P31`, which will reuse `RefusalKey::PrOpen`).
- Any non-GitHub forge adapter or SQLite schema migrations.

### Tests & Tasks
- [x] [P27-T00] Scope per owner approval (2026-12-17) and promote `[?]` → `[~]`: `RefusalKey::PrOpen` (`BROT504:pr-open`, `soft-risk`, overridable); `CheckPorts.forge` + plan-scoped `PlanForgeCache` (fresh step 10b); `docs/design.md`, `docs/requirements.md`, and `CONFORMANCE.md` updates
- [x] [P27-TS01] Unit & contract tests first (`clean/model.rs`, `clean/forge.rs`, `clean/policy.rs`, `crates/core/tests/contract_branch.rs`): catalog pins `RefusalKey::PrOpen` (`BROT504:pr-open`, overridable, `soft-risk`); `forge::check` refuses `Open` with URL/branch evidence, passes `Merged`/`Closed`, and preserves `BROT401`/`BROT102`/`BROT103` on forge failures; `PrType` contract clears `PrOpen` for open PRs
- [x] [P27-TS02] Pipeline & CLI E2E tests first (`service/clean/tests.rs`, `tests/clean_soft_delete_modes.rs`, `tests/p05_e2e.rs`, `tests/p05_network.rs`): open PR refuses `BROT504:pr-open` (`soft-risk`) in dry-run and real clean without closing and makes one `gh pr view` in dry-run; merged/closed PR cleans as `low` risk (`MarkOnly`, zero `gh pr close`); overridden open PR closes preserving `headRefName` and stays `soft-risk` under `auto-low-risk`; a PR reopened before step 10b refuses `BROT509` and releases the claim
- [x] [P27-T01] Add `RefusalKey::PrOpen` (`BROT504:pr-open`, `soft-risk`, overridable) in `crates/core/src/clean/model.rs`
- [x] [P27-T02] Add `forge: &'a dyn ForgeEffects` to `CheckPorts`, implement live PR check in `crates/core/src/clean/forge.rs`, and wire plan-scoped `PlanForgeCache` in `crates/core/src/service/clean/pipeline.rs` (keeping step 10b uncached; validate `mode::resolve` right after stage 1 before stage-2 forge calls)
- [x] [P27-T03] Update `docs/design.md` (§6.2, §9.1, §9.2, §17), `docs/requirements.md` (FR-DEL-4), `CONFORMANCE.md`, and `README.md`
- [x] Regression Test Status
      2026-12-17, macOS arm64: `make check`; `just all` (fmt, clippy `-D warnings`, typecheck, 1275/1275 tests, doc tests, cargo-deny bans, no-tokio); `just test-slow` (144/144 slow tests, with `hook_bench` verified standalone at 34.6 ms p50 / 93.3 ms p95); `just msrv` (Rust 1.96).

### Deliverable
```sh
brot object clean obj_3                                # open PR: refuses with BROT504:pr-open
brot object clean obj_3 --force --override BROT504:pr-open   # closes PR, preserves remote branch
```

### Automated Verification
- `make check`, `just all`, and `just test-slow` pass

### Manual Verification
- Clean an already-merged PR (marks cleaned) and dry-run an open PR (refuses with `BROT504:pr-open`)

---

## [x] Project P28: Worktree default `archive` mode and backup-ref lifecycle (version not assigned)
**Goal/Requirement**: Make `archive` the default delete mode for linked worktrees so `brot object restore <id>` works uniformly across local types, keep hidden Git backup refs (`refs/brot/backup/<obj-id>/<k>`) rather than tags, and add first-class visibility and retention-based purging for backup refs (owner decisions, 2026-12-17).
- **Depends on:** none (foundation for `P29` auto-purge and `P31` remote-branch backup refs).
- **Version:** the `feat/p28-worktree-archive-backup-refs` branch declares workspace version `0.10.0`, carried over from P26, which shipped as `v0.10.0` on 2026-12-17. Assign a version above `0.10.0` before release.
- **Owner decisions (2026-12-17):**
  - **Keep hidden refs, never `refs/tags/`:** `refs/brot/backup/<obj-id>/<k>` avoids accidental `git push --tags`, CI tag triggers, and `git describe` / `git tag` clutter. Solve discoverability inside `brot` instead of using Git tags.
  - **Worktree default mode = `archive`:** for a clean worktree, the archive bundle is just a small `manifest.json`, and `brot object restore <id>` works consistently without remembering `--mode archive`. Keep explicit `backup-ref` (lightweight ref-only removal, no archive bundle; also used as clean fallback for stale entries whose directory is already missing) and `hard` (no ref, no archive) modes.
  - **Unified retention model:** backup refs share the same default retention window and purge model (`delete.quarantine-retention = "14d"`) as quarantine files and worktree archives. When a worktree archive is purged (for age or `P29` size cap), both the archive bundle and its `refs/brot/backup/…` ref(s) are removed together.
- **Storage & operations:**
  - Migration 8 (`src/migrations/008_backup_refs.sql`, `schema_version = 8`) adds `backup_refs` (`id`, `object_id`, `quarantine_item_id`, `repo_common_dir`, `ref_name`, `sha`, `created_at`, `state` CHECK IN `'held','restored','purged'`, `closed_at`).
  - Surface held backup refs in `brot quarantine list` (table + JSON with backwards-compatible `held` + new `backup_refs`, showing object ID, repo, ref name, SHA, age, and `brot object restore <id>`).
  - Purge expired or named backup refs via atomic compare-and-delete `git update-ref` (handling moved/deleted repos and already-absent refs gracefully without aborting the rest of the purge); Git's normal `git gc` reclaims unreachable objects afterward.

**Out of Scope**
- Running `git gc` or `git prune` inside user repositories.
- Writing backup refs under `refs/tags/`.
- Opportunistic background auto-purge and `10GiB` size eviction (`P29`).

### Tests & Tasks
- [x] [P28-T00] Scope with the owner and promote `[?]` → `[~]`: `quarantine list`/`purge` surface, worktree `archive` (default) / `backup-ref` / `hard` modes with stale-entry fallback, and Migration 8 (`backup_refs`)
- [x] [P28-TS01] Mode & config tests: worktree defaults to `archive`; explicit `archive`, `backup-ref`, and `hard` accepted via `--mode` and `[delete.mode-by-type]` (`hard` forbidden in project config); stale entry falls back cleanly to `backup-ref` unless `--mode archive` is forced explicitly (`crates/core/src/clean/mode.rs`, `crates/core/src/config.rs`, `tests/backup_refs.rs`)
- [x] [P28-TS02] Migration 8 & store contract tests: v7→v8 migration adds `backup_refs` preserving existing rows and FKs; `InMemoryStore` and `SqliteStore` contract covers `backup_refs` CRUD, constraints, export/import round-trip, and `db prune` keeping objects with held backup refs (`tests/migrations.rs`, `tests/db_sqlite.rs`, `crates/core/src/store/contract/clean.rs`, `crates/core/src/dbio.rs`)
- [x] [P28-TS03] Worktree default-archive & backup-ref lifecycle tests (unit + real-git slow): worktree clean without `--mode` creates archive + `backup_refs` row, appears in `quarantine list` (table + JSON), restores cleanly (marking `backup_refs` `restored` and removing the ref), and purges archive + linked `refs/brot/backup/…` together (`tests/backup_refs.rs`, `crates/core/src/service/quarantine_tests.rs`)
- [x] [P28-TS04] Standalone backup-ref list, restore, and purge tests: local branch and `--mode backup-ref` worktree record `backup_refs`, appear in `quarantine list`, restore cleanly, and purge by retention / `--older-than` / `<id>` while handling moved/deleted repos, already-absent refs, and SHA mismatches without aborting the rest of the purge (`tests/backup_refs.rs`, `crates/core/src/service/quarantine_tests.rs`)
- [x] [P28-T01] Add Migration 8 (`src/migrations/008_backup_refs.sql`, `schema_version = 8`), `BackupRefRow`/`BackupRefState` model types, `Store` primitives (`InMemoryStore` + `SqliteStore`), and `dbio` export/import/prune support
- [x] [P28-T02] Flip `worktree` default delete mode to `archive`, add `backup-ref` to `worktree` allowed modes, and add clean stale-entry fallback to `backup-ref`
- [x] [P28-T03] Record `backup_refs` rows on worktree (`archive` / `backup-ref`) and local-branch (`backup-ref`) cleans (and crash recovery), surface held backup refs in `brot quarantine list`, mark restored & clean up refs on `brot object restore`, and unify linked + standalone backup-ref purging in `brot quarantine purge`
- [x] [P28-T04] Update existing tests and snapshots affected by default worktree `archive` mode and `schema_version = 8`, plus update `docs/design.md`, `docs/requirements.md`, `README.md`, and `CONFORMANCE.md`
- [x] Regression Test Status
      2026-12-17, macOS arm64: `make check`; `just all` (fmt, clippy `-D warnings`, typecheck, 1280/1280 tests, doc tests, cargo-deny bans, no-tokio); `just test-slow` (146/146 slow tests); `just msrv` (Rust 1.96).

### Deliverable
```sh
brot object clean obj_1 --yes     # worktree defaults to archive -> quarantined, restorable via brot object restore obj_1
brot quarantine list              # shows quarantined files, worktree archives, and held backup refs
brot quarantine purge             # deletes expired quarantine items and their refs/brot/backup/... refs
```

### Automated Verification
- `make check`, `just all`, and `just test-slow` pass (real-git worktree archive/restore and backup-ref purge tests)

### Manual Verification
- Clean a scratch worktree without `--mode`, verify archive + backup ref appear in list, restore once, clean again, and purge with `--older-than 0s` verifying both bundle and `refs/brot/backup/…` are removed

---

## [x] Project P29: Quarantine auto-purge, `10GiB` size cap, and `stderr` notices (version not assigned)
**Goal/Requirement**: Make quarantine (including worktree archives and `P28` backup refs) self-maintaining by default via opportunistic background purging (no cron), a `10GiB` oldest-first size cap, and configurable `stderr` reminders when auto-purge is set to `notify` (owner decisions, 2026-12-17).
- **Depends on:** `P28` (merged in PR #55; provides `backup_refs` and unified `quarantine_purge` across files, directories, worktree archives, and backup refs).
- **Owner decisions (2026-12-17):**
  - **Config keys (user/system only; forbidden in project `.brot/brot_config.toml` with `BROT203`):**
    - `delete.auto-purge = "background" | "notify" | "off"` — default **`"background"`**.
    - `delete.quarantine-max-size` — default **`"10GiB"`** (`"0"` or `"unlimited"` disables size eviction; parses `B`, `KiB`/`KB`, `MiB`/`MB`, `GiB`/`GB`, `TiB`/`TB`).
    - `delete.quarantine-retention` — keeps existing **`"14d"`** default.
    - `delete.notify-when-non-tty` — bool, default **`false`** (controls non-TTY `stderr` notices in `notify` mode; always suppressed under `--quiet` and never written by `brot hook` or `brot quarantine purge`).
  - **Size accounting (Migration 9, `schema_version = 9`):** `src/migrations/009_quarantine_size_bytes.sql` adds nullable `size_bytes INTEGER` on `quarantine_items` and index `quarantine_items_state_moved(state, moved_at)`. Recorded during the existing capture walk for files/directories (deduplicated by `(dev, ino)` across regular files and symlinks) and from written bundle bytes for worktree archives, so checking age and total size is a single `<1 ms` SQLite query with zero disk traversal. Standalone Git backup refs contribute ~0 bytes toward the `10GiB` cap and expire by age (`14d`); worktree archive bundles count exact `size_bytes` toward `10GiB` and evict bundle + linked backup refs together.
  - **Eviction order:** when purging without explicit IDs, select `held` rows older than the retention window and rows with `destroy_started_at IS NOT NULL`, plus expired standalone `backup_refs`; unless `--older-than` explicitly overrides or `quarantine-max-size` is disabled (`0` / `unlimited`), evict remaining positive-size `held` rows oldest-first (`moved_at ASC`, tie-break `id ASC`) until `SUM(size_bytes) <= quarantine-max-size`. Never touch `pending` rows or locked objects.
  - **Opportunistic background runner (no cron):** `src/auto_purge.rs` reuses `src/refresh.rs`'s detached child + non-blocking `flock` (`<db-dir>/locks/auto-purge.lock` held via child stdin) + `process_group(0)` + `BROT_AUTO_PURGE_CHILD=1` recursion guard + watchdog deadline (`120s` + `5s` grace, code-only logging to `$XDG_STATE_HOME/brot/auto-purge.log`) pattern. Triggered after eligible normal CLI commands that opened the DB; never triggered on `brot hook` (preserving `<100 ms` p95 hook latency, zero extra spawns, and zero-`stderr` contract), `brot quarantine purge`, `brot quarantine list`, `brot object restore`, `brot config`, `brot db export|import`, `brot doctor`, dry-runs, `--version`, or `--help`.
  - **`notify` mode:** when `auto-purge = "notify"` and eligible items or backup refs exist (and not `--quiet`, and stderr is a TTY or `delete.notify-when-non-tty = true`), print one concise line to `stderr` naming ready count, trigger (oldest age past retention and/or held size exceeding cap), and `'brot quarantine purge --dry-run'`.

**Out of Scope**
- System cron, `launchd`, or `systemd` timer installation.
- Cross-volume quarantine copy (`P10` stays retired `[-]`).
- Remote-branch cleanup (`P31`, parallel Wave 2 sibling).
- Running `git gc` or `git prune` inside user repositories.

### Tests & Tasks
- [x] [P29-T00] Scope and promote `[?]` → `[~]`: finalize config keys (`delete.auto-purge`, `delete.quarantine-max-size`, `delete.notify-when-non-tty`), byte-size parser (`B`, `KiB`/`KB`, `MiB`/`MB`, `GiB`/`GB`, `TiB`/`TB`, `0`, `unlimited`), Migration 9 (`size_bytes` + `quarantine_items_state_moved`), lock/watchdog timings, and `stderr` notice format
- [x] [P29-TS01] Config & byte-size parser tests: `delete.auto-purge` (`background` default, `notify`, `off`, invalid), `delete.quarantine-max-size` (`10GiB` default, binary/SI units, decimals, `0`/`unlimited`, invalid/negative/overflow), `delete.notify-when-non-tty` (`false` default), project-layer `BROT203` refusals for all three, and `brot config view [--show-origin]` (`crates/core/src/config.rs`, `tests/integration/config.rs`)
- [x] [P29-TS02] Migration 9, store contract & `size_bytes` capture tests: v8→v9 migration adds nullable `size_bytes` and index preserving legacy rows; `InMemoryStore` and `SqliteStore` contract covers `set_quarantine_size`, `quarantine_summary`, and export/import round-trip; single files, directories (with hard-link dedup), and worktree archive bundles record exact `size_bytes` (`tests/integration/migrations.rs`, `crates/core/src/store/contract/clean.rs`, `crates/core/src/service/quarantine_tests.rs`, `tests/p05/p29_auto_purge.rs`)
- [x] [P29-TS03] Size-cap oldest-first eviction tests: age-expired rows purge first, then remaining held items evict oldest-first (`moved_at ASC`, tie-break `id ASC`) until `SUM(size_bytes) <= max_size`; worktree archive size eviction removes bundle + linked `backup_refs` together; standalone `backup_refs` expire by retention only; `--older-than` overrides to age-only; `0`/`unlimited` disables size cap; `pending` rows and locked objects never touched (`crates/core/src/service/quarantine_tests.rs`, `tests/p05/p29_auto_purge.rs`)
- [x] [P29-TS04] Detached background auto-purge runner tests: eligible normal CLI commands asynchronously purge expired and over-cap items without altering stdout/stderr; `<db-dir>/locks/auto-purge.lock` prevents concurrent pile-up; `BROT_AUTO_PURGE_CHILD=1` recursion guard prevents self-spawning; watchdog deadline stops cleanly; missing DB is never created by child; failure logs error code only (no paths) to `auto-purge.log`; `auto-purge = "off"` spawns nothing (`tests/p05/p29_auto_purge.rs`)
- [x] [P29-TS05] `notify` mode `stderr` formatting, suppression & hook silence tests: `notify` emits one concise line on `stderr` (clean `stdout`) for age, size-cap, and backup-ref triggers; honors `notify-when-non-tty` and suppresses under `--quiet`; never emitted on `brot quarantine purge` or `brot hook`; `hook_bench` p95 < 100 ms and zero-stderr/zero-spawn hook invariants preserved (`crates/core/src/service/quarantine_tests.rs`, `tests/p05/p29_auto_purge.rs`, `tests/integration/hook_bench.rs`)
- [x] [P29-T01] Add Migration 9 (`src/migrations/009_quarantine_size_bytes.sql`, `schema_version = 9`), `QuarantineRow.size_bytes`, `QuarantineSummary`, `StoreRead::quarantine_summary`, `StoreTx::set_quarantine_size` (`InMemoryStore` + `SqliteStore`), and `dbio` support
- [x] [P29-T02] Record exact `size_bytes` during file/directory capture walk (`capture.rs`) and worktree archive bundle write (`worktree_archive.rs`) via `ExecHost::set_quarantine_size`, and surface `size_bytes` in `HeldItem`
- [x] [P29-T03] Add `AutoPurgeMode`, `ByteSizeValue`, `format_bytes`, and `delete.{auto-purge,quarantine-max-size,notify-when-non-tty}` with project-layer `BROT203` restrictions to `crates/core/src/config.rs` and `crates/cli/src/config.rs`
- [x] [P29-T04] Implement oldest-first size-cap eviction in `Services::quarantine_purge` and `evaluate_auto_purge` / `format_notify_line` in core
- [x] [P29-T05] Implement detached background auto-purge runner (`src/auto_purge.rs`), watchdog and error-code-only logging in `src/main.rs`, and post-command dispatch in `crates/cli/src/lib.rs`
- [x] [P29-T06] Update affected schema/config tests and snapshots (`migrations`, `cli_doctor`, `db`, `db_sqlite`, `config_view_*`, `version_json`), plus update `docs/design.md`, `docs/requirements.md`, `README.md`, and `CONFORMANCE.md`
- [x] Regression Test Status
      2026-12-17, macOS arm64: `make check`; `just all` (fmt, clippy `-D warnings`, typecheck, 1308/1308 tests, doctests, cargo-deny bans, no-tokio); `just test-slow` (146/146 slow tests including `hook_bench` p95 < 100 ms); `just msrv` (Rust 1.96).

### Deliverable
```toml
# ~/.config/brot/brot_config.toml (built-in defaults)
[delete]
quarantine-retention = "14d"
quarantine-max-size = "10GiB"
auto-purge = "background"          # background | notify | off
notify-when-non-tty = false
```

### Automated Verification
- `make check`, `just all`, `just test-slow` (including `hook_bench` p95 < 100 ms), and `just msrv` pass

### Manual Verification
- Verify background auto-purge clears expired/oversized scratch quarantine items without blocking CLI output, and `auto-purge = "notify"` prints the summary to `stderr` only

---

## [x] Project P30: Local-branch GitHub PR merge auto-check (version not assigned)
**Goal/Requirement**: Keep `BROT504:unmerged` as the gate against deleting unmerged local branches, and add a deterministic GitHub PR merge auto-check so squash-merged and rebase-merged branches clean without false refusals while still blocking local commits added after merge (owner decisions, 2026-12-17).
- **Depends on:** none (stands alone on `main` with zero schema migrations; `ForgeEffects::prs_for_branch` uses `--state all` so Wave 2 `P31` reuses the same lookup).
- **Version:** the `feat/p30-local-branch-pr-merge-check` branch declares workspace version `0.10.0`, carried over from P26, which shipped as `v0.10.0` on 2026-12-17. Assign a version above `0.10.0` before release.
- **Behavior:**
  - Keep existing local ancestry (`git merge-base --is-ancestor`) and remote-tracking (`refs/remotes/`) checks first (zero network calls when local Git already proves the branch merged).
  - Controlled by `[clean] check-pr-merge = "auto" | "never"` (default `"auto"`, strictly ordered `never < auto`: a project config may tighten `auto -> never` and must not loosen `never -> auto`, `BROT203`).
  - Resolve the GitHub `<owner>/<repo>` slug from the branch's upstream remote URL (`branch.<name>.remote`), falling back to `origin`, handling `https://github.com/o/r(.git)`, `ssh://git@github.com/o/r(.git)`, and `git@github.com:o/r(.git)` while ignoring non-GitHub remotes.
  - When local checks report unmerged, `check-pr-merge == "auto"`, and a GitHub slug resolves, query `gh pr list --repo <owner/repo> --head <branch> --state all --json number,url,state,headRefOid,mergedAt --limit 10` (bounded timeout, `GH_PROMPT_DISABLED=1`, never a shell) and filter for `PrState::Merged`.
  - **Deterministic SHA match:** pass only when `local_sha == pr.headRefOid` or (`pr.headRefOid` exists locally and `git merge-base --is-ancestor local_sha pr.headRefOid` exits 0). Surface `merged via PR #<n> (<url>)` in plan notes/output when cleared. If a merged PR exists for the branch name but local commits exist beyond or diverged from `pr.headRefOid`, keep `BROT504:unmerged` and explicitly name both SHAs and the PR URL.
  - **Fail-safe offline/unauthenticated:** if `gh` is missing, unauthenticated, or offline, keep `BROT504:unmerged` with a clear hint rather than crashing or silently passing. Never run `gh` calls on `brot hook` paths.

**Out of Scope**
- Auto-running `git fetch` behind the user's back.
- Non-GitHub forges.
- Remote-branch deletion (`P31`) or SQLite schema migrations.

### Tests & Tasks
- [x] [P30-T00] Scope and promote `[?]` → `[~]`: finalized remote-slug resolution (upstream remote with `origin` fallback, HTTPS/SSH/SCP GitHub URLs), `[clean] check-pr-merge` config key with project-layer anti-loosening guard, reusable `ForgeEffects::prs_for_branch` (`--state all`), and `merged via PR #<n> (<url>)` plan note
- [x] [P30-TS01] Config tests: `[clean] check-pr-merge = "auto" | "never"` defaults to `"auto"`, rejects invalid values/types with `BROT203`, allows project-layer tightening (`auto -> never`), refuses project-layer loosening (`never -> auto`), and surfaces in `brot config view [--show-origin]` without opening the database
- [x] [P30-TS02] Forge adapter & URL parser tests: `parse_github_slug` covers HTTPS/SSH/SCP GitHub URLs and ignores non-GitHub/malformed URLs; `GhCli::prs_for_branch` runs `gh pr list --repo <o/r> --head <branch> --state all --json number,url,state,headRefOid,mergedAt --limit 10` bounded in its own process group, parses all states, and classifies auth/network/tool failures
- [x] [P30-TS03] Branch check unit tests: local merged/remote-tracking passes make zero `gh` calls; squash-merged exact `local_sha == headRefOid` and local ancestor match pass with `merged via PR #<n> (<url>)`; post-merge extra commit refuses `BROT504:unmerged` naming both SHAs and PR URL; open/closed-unmerged PRs refuse `BROT504:unmerged`; offline/`gh` failure keeps `BROT504:unmerged` + hint; `check-pr-merge = "never"` and non-GitHub remotes make zero `gh` calls
- [x] [P30-TS04] End-to-end integration & hook-isolation tests: real `brot` + real `git` + stub `gh` verify `--dry-run` and real clean for squash-merged/ancestor-matched branches, post-merge extra commit refusal, offline/missing-`gh` fail-safe + `--override BROT504:unmerged`, `check-pr-merge = "never"`, and zero `gh` calls on `brot hook` paths
- [x] [P30-T01] Add `CheckPrMerge` (`[clean] check-pr-merge`) in `crates/core/src/config.rs` and expose it in `crates/cli/src/config.rs` (`config view` table, JSON, and snapshots)
- [x] [P30-T02] Add `BranchPrInfo` and `ForgeEffects::prs_for_branch` in `crates/core/src/ports.rs`, implement `GhCli::prs_for_branch` in `src/adapters.rs`, and extend `FakeForgeEffects` in `crates/core/src/fakes/clean.rs`
- [x] [P30-T03] Add `parse_github_slug`, wire `forge` + `check_pr_merge` into `CheckPorts` and `notes` into `TypeCheck` / `PlanView`, and implement deterministic PR merge auto-check in `crates/core/src/clean/git/branch.rs`
- [x] [P30-T04] Update `docs/design.md`, `docs/requirements.md`, `CONFORMANCE.md`, and `PROJECTS.md`
- [x] Regression Test Status
      2026-12-17, macOS arm64: `make check`, `just all` (1,285 tests passed, doctests, `cargo deny`, `no-tokio`), `just test-slow` (144 passed, including `hook_bench`, `p05_network`, `clean_branch`, `p05_e2e`), and `just msrv` (Rust 1.96) all pass.

### Deliverable
```sh
brot object clean obj_2 --dry-run   # squash-merged branch: passes with note `merged via PR #42 (https://github.com/o/r/pull/42)`
```

### Automated Verification
- `make check`, `just all`, and `just test-slow` pass

### Manual Verification
- Test dry-run against a real squash-merged local branch with and without an extra local commit on top

---

## [x] Project P31: Remote-branch PR-aware cleanup (version not assigned)
**Goal/Requirement**: Supersede retired `P11` by implementing safe, PR-aware remote branch deletion (`FR-DEL-7`) with local backup refs and `--force-with-lease`, automatically cleaning remote branches whose associated PR is merged while gating closed-unmerged and open PRs behind manual overrides (owner decisions, 2026-12-17).
- **Depends on:** `P27` (`BROT504:pr-open`), `P28` (`backup_refs` tracking and purge), `P30` (`GhCli` branch-to-PR lookup). Zero SQLite migrations (reuses `DeleteMode::BackupRef` / `DeleteMode::Hard` in `clean_claims` and `backup_refs` from Migration 8; `DeleteMode::Print` takes no claim).
- **Version:** the `feat/p31-remote-branch-pr-cleanup` branch declares workspace version `0.10.0`, carried over from P26 (`v0.10.0`). Assign a version above `0.10.0` before release.
- **Owner decisions (2026-12-17):**
  - **Hard stop (never overridable):** `RefusalKey::DefaultBranch` (`BROT504:default-branch`, `hard-stop`) refuses deleting the repository's default branch (`refs/remotes/<remote>/HEAD` and `git ls-remote --symref <remote> HEAD`).
  - **Already deleted on remote:** probe via `git ls-remote --symref -- <remote> HEAD refs/heads/<name>`; if `refs/heads/<name>` is already absent (e.g. GitHub auto-delete already ran), pass as `low` risk, plan `Effect::MarkOnly` (plus best-effort `Effect::GitTrackingRefPrune` when a stale local tracking ref still exists), and mark `cleaned`.
  - **Associated PR is `Merged` matching remote SHA `S`:** `low` risk — verify remote URL matches stored locator (`BROT507` on drift), verify local repo completeness (`BROT504:partial-clone`), fetch exact remote ref into `refs/brot/backup/<obj-id>/<k>` (`git fetch --no-tags --no-write-fetch-head`), verify the backup ref points at `S` (`BROT509` if moved) and passes `rev-list --objects --missing=error`, mark `effect_started_at`, run `git push --force-with-lease=refs/heads/<name>:<S> -- <remote> :refs/heads/<name>`, prune local tracking ref best-effort, and record a held `backup_refs` row. If commits were pushed after merge so `S != pr.head_ref_oid`, treat as unmerged (`BROT504:unmerged`).
  - **Associated PR is `Closed` (unmerged):** overridable `soft-risk` refusal `BROT504:pr-closed-unmerged` (do not silently wipe remote WIP from a closed-but-unmerged PR without explicit override).
  - **Associated PR is `Open` or no PR found / `gh` unavailable:** overridable `soft-risk` refusal (`BROT504:pr-open` for open PRs; `BROT504:unmerged` with clear hint when no PR exists, `gh` fails/offline, `check-pr-merge = "never"`, or non-GitHub remote explicitly forced into delete mode).
  - **Restore:** `brot object restore <id>` verifies `refs/brot/backup/<obj-id>/<k>` still points at `S`, verifies remote URL has not drifted (`BROT507`), checks remote absence (`BROT507` if occupied), pushes `git push --force-with-lease=refs/heads/<name>: -- <remote> <backup-ref>:refs/heads/<name>`, marks `backup_refs` `restored`, marks object `active`, and removes the consumed local backup ref best-effort.
  - **Modes (`--mode` and `[delete.mode-by-type] remote-branch`):** `backup-ref` (default for GitHub remote branches: fetch backup ref + leased push delete), `print` (print-only fallback preserving P05 `PrintCommand` behavior; default for non-GitHub remotes), and `hard` (leased push delete without local backup ref; forbidden in project config, `soft-risk`). Local `branch` config remains separate.
  - **Crash recovery (`ClaimKind::RemoteBranch` / `RemoteBranchHard`):** before `effect_started_at`, release (cleaning up any untracked local `claim.backup_ref` best-effort); after `effect_started_at`, verify remote URL and probe remote via `ls-remote --heads` (absent -> `FinishCleaned` recording any local backup ref and pruning stale tracking ref; present -> `Release` cleaning up any untracked local backup ref; unreachable -> `RepositoryUnreadable`).

**Out of Scope**
- Deleting remote tags or non-branch refs.
- Non-GitHub PR state lookups (non-GitHub remotes fall back cleanly to `print` mode or explicit override).
- SQLite schema migrations (`P29` owns Migration 9).

### Tests & Tasks
- [x] [P31-T00] Scope and promote `[?]` → `[~]`: record `P11` supersession, finalize `RefusalKey::DefaultBranch` (`BROT504:default-branch`, never-overridable) & `RefusalKey::PrClosedUnmerged` (`BROT504:pr-closed-unmerged`, overridable), `DeleteMode::Print` + `[delete.mode-by-type] remote-branch` (zero migrations), `Effect::GitBranchDeleteRemote` / `GitTrackingRefPrune`, `ClaimKind::RemoteBranch` / `RemoteBranchHard`, and `object restore` push-back
- [x] [P31-TS01] Model, mode, config, policy & recovery unit tests first (`clean/model.rs`, `clean/overrides.rs`, `clean/mode.rs`, `config.rs`, `clean/policy.rs`, `clean/recovery/tests.rs`): catalog pins `BROT504:pr-closed-unmerged` (`soft-risk`, overridable) and `BROT504:default-branch` (`hard-stop`, never-overridable); remote-branch mode precedence (`--mode` → `remote-branch` config → `backup-ref` for GitHub / `print` for non-GitHub, separate from local `branch`, project config forbids `hard` and `print -> backup-ref` loosening); `ClaimKind::RemoteBranch` / `RemoteBranchHard` recovery table
- [x] [P31-TS02] Remote branch check/plan/execute/contract unit tests (`clean/git/remote.rs`, `crates/core/tests/integration/contract_branch.rs`): default-branch hard stop (local symref and remote `ls-remote --symref`); remote URL drift refusal (`BROT507`); shallow/partial-clone completeness guard (`BROT504:partial-clone`); already-absent remote marks cleaned + prunes stale tracking ref; merged PR exact SHA match passes (`low` risk) with note; post-merge commit mismatch refuses `BROT504:unmerged`; open PR refuses `BROT504:pr-open`; closed-unmerged PR refuses `BROT504:pr-closed-unmerged`; offline/`gh` error fails safe to `BROT504:unmerged`; `print` mode remains local-only; remote move before backup or on push refuses `BROT509` without leaving orphan backup refs; `BranchType` contract passes for `print`, `backup-ref`, `hard`, and already-gone remote branches
- [x] [P31-TS03] Real-git + stub-`gh` end-to-end tests (`tests/p05/clean_remote_branch.rs`, `tests/p05/p31_remote_branch_cleanup.rs`): real bare remote behind GitHub SSH URL shim + stub `gh` verifies default-branch hard stop (`BROT504:default-branch`, cannot override), already-gone remote marks `cleaned` (even without local tracking ref), merged PR pins `refs/brot/backup/<id>/<k>`, records `backup_refs`, lists in `quarantine list`, deletes remote branch (preserving same-named tag), restores via `brot object restore <id>` (refusing `BROT507` when occupied or repointed), purges via `quarantine purge`, refuses post-merge extra commit, refuses closed-unmerged (`BROT504:pr-closed-unmerged`) and succeeds on override, refuses open (`BROT504:pr-open`), rejects moved remote SHA cleanly (`BROT509`), supports `--mode hard` and `--mode print` / `[delete.mode-by-type] remote-branch`, and recovers crashed cleans before/during/after remote push without leaving orphan backup refs
- [x] [P31-T01] Add `RefusalKey::PrClosedUnmerged` & `RefusalKey::DefaultBranch`, `DeleteMode::Print` & `"remote-branch"` config/CLI/mode resolution, and `CheckPorts.delete_mode`
- [x] [P31-T02] Implement PR-aware remote branch `check()` / `plan_clean_with_mode()`, remote URL drift & completeness checks, `Effect::GitBranchDeleteRemote` & `Effect::GitTrackingRefPrune`, `LsRemoteCache` (`ls-remote` sharing between stages 2 and 5, fresh in step 10b), step-2b missing-tracking-ref allowance for delete modes, and `plan_view` support
- [x] [P31-T03] Implement `ClaimKind::RemoteBranch` / `RemoteBranchHard` crash recovery (`clean/recovery.rs`, `service/recover.rs`) and remote-branch `brot object restore` push-back (`service/quarantine.rs`)
- [x] [P31-T04] Update `docs/design.md`, `docs/requirements.md`, `README.md`, `CONFORMANCE.md`, and mark P31 `[x]` in `PROJECTS.md`
- [x] Regression Test Status
      2026-12-17, macOS arm64 (rebased onto `origin/main` `cbf7464`): `make check`, `just all` (1,326 tests passed, doctests, `cargo deny`, `no-tokio`), `just test-slow` (146 slow tests passed), and `just msrv` (Rust 1.96) all pass.

### Deliverable
```sh
brot object clean obj_4 --yes       # merged PR remote branch: pins refs/brot/backup/4/1, runs leased delete
brot object restore obj_4           # pushes backup ref back to origin if needed
```

### Automated Verification
- `make check`, `just all`, and `just test-slow` (real local bare-remote git tests + stub `gh`) pass

### Manual Verification
- End-to-end clean + restore against a disposable remote branch on a test repo (both merged-PR and closed-unmerged-PR cases)

---

## [x] OpenCode v2.5.1 harness parity upgrade (version not assigned)
**Goal/Requirement**: Audit and upgrade `brot`'s existing OpenCode harness support against live `opencode v2.5.1`, closing every verified gap across hook fixtures, `session-forked`, `post-compact`, `pre-tool`, read-only SQLite liveness, `package.json` plugin-version discovery, home exclusions, `brot doctor` detection (`opencode.json`/`opencode.jsonc`, package directories, `$XDG_CACHE_HOME/opencode/npm/`, `"-<pattern>"` disables, `~/.opencode/plugins/`, workspace `.opencode/`), and companion plugin packaging in `bitrot-sanitation-skill`.
- **Depends on:** none (zero schema migrations; `opencode` is already in `sessions.harness`).
- **Companion work:** `smorinlabs/bitrot-sanitation-skill` branch `feat/opencode-hooks-support` (`plugins/brot/opencode/package.json`, `brot.js` `ctx.session.get` `forkedFrom` + `PLUGIN_ROOT` + per-session `directory` + `session.deleted` cleanup + tests/docs).

### Tests & Tasks
- [x] Capture sanitized live `opencode v2.5.1` fixtures in `tests/fixtures/hooks/opencode/` (`session.created.root-v251.json`, `session.deleted.json`, `session.execution.interrupted.user.json`, `session.compaction.{started,ended}.json`, `tool.execute.before.shell-v251.json`, `tool.execute.after.shell-env-v251.json`, `session.tool.failed.guard-deny-v251.json`) and refresh `docs/research/opencode.md`, `docs/research/p04-hook-payloads.md`, and `tests/fixtures/hooks/opencode/README.md`
- [x] Accept raw `session.forked` event envelopes (`data.parentID`) alongside `{sessionID, forkedFrom}` in `crates/core/src/hook/opencode.rs`; add `package.json` to `plugin_version()` manifest discovery in `src/hook.rs`; add `.local/state/opencode` and `.opencode` to `HOME_EXCLUSIONS`
- [x] Implement strict immutable read-only OpenCode `LivenessPort::natively_listed` against `session_v2.time_archived` (skipping with `WouldBlock` whenever `-wal`/`-shm`/`-journal` exist, verified byte-identical in `tests/integration/opencode_records.rs`)
- [x] Upgrade `brot doctor` OpenCode detection (`crates/core/src/harness_config.rs`, `src/harness_config.rs`, `crates/core/src/service/doctor_hooks.rs`) with zero-dependency JSONC parsing, package subdirectories, `$XDG_CACHE_HOME/opencode/npm/` cached package resolution, `"-<pattern>"` disables (`Trust::NotTrusted` + consent advice), `~/.opencode/plugins/`, and workspace `.opencode/` / `opencode.json[c]`
- [x] Update documentation (`docs/hook-contract.md`, `docs/design.md`, `docs/requirements.md`, `docs/setup.md`, `README.md`, `PROJECTS.md`) and tests/snapshots (`hook_adapters`, `harness_config`, `opencode_records`, `liveness_adapter`, `cli_hook`)

---

## [x] Pi (`@earendil-works/pi`) harness support (schema v12; version not assigned)
**Goal/Requirement**: add first-class support for Pi (`@earendil-works/pi`) as a 7th harness across hook ingestion, session/fork/new lineage, post-compaction context, pre-tool raw-delete guard, rule matrix (`HarnessMatrix` / `RuleHarnessArg`), `PI_SESSION_ID` attribution, `~/.pi` home exclusion, schema migration v12, and read-only `brot doctor` detection.
- Research & contract: `docs/research/pi.md` (C1–C13 gap table verified against Pi 1.10.0 source and live isolated probes).
- Hook events: `session-start` (`session_start` with `startup`/`resume`/`reload`/`new`/`fork`, `forkedFrom` including CLI `pi --fork`, `clearedFrom`), `session-end` (`session_shutdown`, with `reason: "reload"` mapped to `ExecutionEnded` so active sessions stay open), `pre-tool` (`tool_call` on `bash`), `post-tool-use` (`tool_result` on `bash` and `write` as `FileChange::Unknown` per D5; `powershell` untracked), `post-compact` (`session_compact`).
- Output contract: JSON envelopes on stdout matching OpenCode (`{"context":"…"}` on `session-start`/`post-compact`, `{"context":"…","decision":"warn","reason":"…"}` / `{"decision":"deny","reason":"…"}` on `pre-tool`, empty stdout otherwise).
- Attribution via `PI_SESSION_ID`; `~/.pi` excluded from automatic file registration; liveness via `sessionFile` mtime (plus `harness_pid` on standalone `pi` binaries; Node-hosted installs keep `harness_pid = NULL`).
- `brot doctor` inspects global `$PI_CODING_AGENT_DIR` (default `~/.pi/agent`) `extensions/` and `settings.json` (`extensions`, local/`npm:`/`git:` `packages`), plus project `<cwd>/.pi/` gated by `<agent_dir>/trust.json` and global `defaultProjectTrust`.

**Out of Scope**
- Built-in subagent lifecycle events (Pi core has no subagent runtime).
- Parsing PowerShell syntax in `powershell` tool calls (POSIX shell lexer only).

### Tests & Tasks
- [x] Adapter, dispatcher, context-envelope, migration v12, rule-matrix, pre-tool guard, and `doctor` fixture tests (`tests/fixtures/hooks/pi/`, `tests/fixtures/harness-config/pi/`, `tests/integration/{hook_adapters,hook_dispatch,hook_context,cli_hook,cli_doctor,harness_config,migrations,liveness_adapter,db,db_sqlite}.rs`)
- [x] `Harness::Pi`, `src/migrations/012_pi_harness.sql`, `crates/core/src/hook/pi.rs`, `crates/core/src/hook/output.rs`, `crates/core/src/rules.rs`, `PI_SESSION_ID` context resolution and detached-runner env stripping, `~/.pi` exclusion, `src/harness_config.rs`, `crates/core/src/service/doctor_hooks.rs`, and `docs/{research/pi,hook-contract,setup,design,requirements}.md` + `README.md`
- [x] Companion Pi TypeScript extension (`plugins/brot/pi/brot.ts`), Pi package manifest (`plugins/brot/package.json`), Node tests, and docs in `bitrot-sanitation-skill` (`feat/pi-hooks-support`)

### Follow-ups (deferred from PR #61)
- [ ] Expand glob patterns (e.g. `./src/*.ts`) and manifest exclusions (`!glob`, `-path`) inside `package.json` `pi.extensions` before applying user package filters in `brot doctor` (PR #61 review thread `4989453421`)
- [ ] Merge cross-scope Pi package-identity overrides (`npm:` / `git:` / local package identity precedence and `autoload: false` deltas between global and project `settings.json`) in `brot doctor` (PR #61 review thread `4989453434`)

### Automated Verification
- `make check`, `just all`, `just test-ci`, `just check-no-sqlite`, and `just msrv` pass in `bitrot-sanitation`
- `just all` and live isolated `pi -e plugins/brot/pi/brot.ts` smoke tests pass in `bitrot-sanitation-skill`

---

## [~] Project P32: DeepSeek Harness (`dsh`) support (schema v13; version not assigned)
**Goal/Requirement**: add first-class support for DeepSeek Harness (`deepseek-harness` / `@deepseek-ai/dsh`, built on `@deepseek-ai/cordis`) as an 8th harness across research, core model, SQLite migration, hook ingestion, pre-tool raw-delete guard, post-compaction context injection, `DSH_SESSION_ID` shell attribution, `.dsh` home-dir exclusion, transcript mtime liveness, and read-only `brot doctor` detection (`docs/research/deepseek-harness.md`).
- **Architecture decision (native Cordis plugin vs experimental command-hook bridges):** ship a native zero-dependency ESM Cordis plugin (`plugins/brot/deepseek-harness/brot.mjs` + `dsh.bundle` manifest in `bitrot-sanitation-skill`) rather than relying on `packages/experimental/hooks-{claude-code,codex}`, because the experimental bridges run inside `dsh`'s workspace shell sandbox (blocking `$XDG_DATA_HOME/brot/brot.db` and stripping `DSH_*`), omit `PostCompact`/`SessionEnd`/`PostToolUseFailure`, drop `parentSessionId`, and flatten structured `write` creation vs update metadata.
- **Events:** `session-start` (`agent/created`, including `origin: "subagent"` and `origin: "side"|"rewind"` / `isSeeded` forks), `session-end` (`agent/disposed`), `pre-tool` (`tools/pre-execute` for local `bash`/`pwsh`), `tool-after` (`tools/result` for local `bash`/`pwsh` one-shot & persistent PTY, structured `write` `create`/`update`, and `str_replace_editor` `create`; remote `host` calls ignored as `remote-host`), `subagent-start` (`subagent/start`), `subagent-stop` (`subagent/end`), `post-compact` (`session/event` `compaction/end`).
- **Output envelopes:** matches OpenCode's in-process plugin JSON contract (`{"context": …}` on `session-start` and `post-compact`; `{"decision":"warn","reason":…,"context":…}` / `{"decision":"deny","reason":…}` on `pre-tool`; empty stdout otherwise).
- **Attribution, exclusions, liveness & `doctor`:** `DSH_SESSION_ID` shell attribution, `~/.dsh` home-dir exclusion, `transcriptPath` mtime liveness (`harness_pid = NULL`), `package.json` fallback in `PLUGIN_ROOT` version discovery, `HarnessMatrix` / `RuleHarnessArg` / detached-runner env scrubbing, and read-only `brot doctor` scanning of `$DSH_HOME/cordis.patch.yml`, `$DSH_HOME/profiles/*/cordis.patch.yml`, and non-builtin bundle patches (`dsh.profile.bundles` → `dsh.bundle.patch`) with `disabled: true` / `!!js` tracking.

**Out of Scope**
- Live `dsh` capture (all payloads are source-verified against `deepseek-ai/deepseek-harness@9e7a0955` / `@deepseek-ai/dsh@0.3.0-rc.4` and flagged in `docs/hook-contract.md` §6).
- Mutating `$DSH_HOME` / `~/.dsh` (`FR-HOOK-17`).

### Tests & Tasks
- [x] [P32-T00] Inspect upstream `deepseek-ai/deepseek-harness@9e7a0955` and author `docs/research/deepseek-harness.md` (C1–C13 gap table, Cordis vs experimental bridge decision, canonical slug `deepseek-harness`)
- [x] [P32-TS01] Add documented fixtures (`tests/fixtures/hooks/deepseek-harness/`, `tests/fixtures/harness-config/deepseek-harness/`), migration v12→v13 test, adapter/dispatcher/context/CLI/doctor integration tests, and updated `insta` snapshots
- [x] [P32-T01] Add `Harness::DeepSeekHarness`, `src/migrations/013_deepseek_harness.sql` (`latest_version() -> 13`), `crates/core/src/hook/deepseek_harness.rs`, output envelopes, `HarnessMatrix` / `RuleHarnessArg`, `DSH_SESSION_ID` attribution & detached-runner scrubbing, `.dsh` exclusion, `transcript_path` liveness, `package.json` plugin-version fallback, and read-only `src/harness_config.rs` Cordis patch scanner
- [x] [P32-T02] Update `docs/hook-contract.md`, `docs/setup.md`, `docs/design.md`, `README.md`, and `PROJECTS.md`
- [x] [P32-T03] Ship companion Cordis plugin + `dsh.bundle` package, Node test suite, and docs in `bitrot-sanitation-skill` (`feat/deepseek-harness-hooks-support`)
- [x] Regression Test Status
      2026-12-19, macOS arm64 (rebased onto `origin/main` `896e089`): `make check`, `just fmt-check`, `just lint` (`-D warnings`), `just typecheck`, `just deny`, `just no-tokio`, `just msrv` (Rust 1.96), full `cargo nextest` suite, `hook_bench::slow::hook_latency_is_within_budget`, and `bitrot-sanitation-skill` `just ci-local` with `BROT_FIXTURES` real-`brot` replay all pass.
- [ ] Support non-JSON YAML flow collections (e.g. `[{insert: [{name: './brot.mjs'}]}]`) in the DeepSeek Harness `cordis.patch.yml` scanner (PR #79 review thread `4989705364`)
- [ ] Avoid suffix `String` allocation when scanning `/* ... */` block-comment terminators in `crates/core/src/harness_config.rs` (`js_tokens`, PR #79 outside-diff note)

### Deliverable
```sh
brot hook deepseek-harness session-start < tests/fixtures/hooks/deepseek-harness/SessionStart.json
brot doctor    # reports deepseek-harness Cordis plugin declaration, trust, events, and DSH_SESSION_ID attribution
```

### Automated Verification
- `make check`, `just all`, targeted `just test-slow`, and `bitrot-sanitation-skill` tests pass

### Manual Verification
- Live isolated `DSH_HOME` capture against `@deepseek-ai/dsh` (verify `agent.inject`, `compaction/end`, `DSH_SESSION_ID` in PTY, and `session.v4.jsonl.zstd` mtime)

---

## [x] Project P33: Built-in `brot skill` command and plugin-aware setup (v0.11.0)
**Goal/Requirement**: Ship the canonical agent workflow guide with progressive disclosure directly inside the `brot` binary (`brot skill view`, `brot skill list`), provide Rex-style plugin-aware harness setup (`brot skill status`, `brot skill install`, `brot skill uninstall`), and cut `smorinlabs/bitrot-sanitation-skill` over to a thin `SKILL.md` wrapper so CLI upgrades keep agent guidance automatically up to date without plugin re-trust churn.
- **Plan:** `docs/plans/2026-12-18-p32-skill-command.md`
- **CLI Standard:** CLI Design Standard v1.4.15 (`standard` tier, Standard noun-verb profile; zero R2.1 waivers).
- **Owner decisions (2026-12-18):**
  - **Command verbs:** `brot skill view [<topic>] [--all] [--static]`, `brot skill list` (`ls`), `brot skill status`, `brot skill install`, `brot skill uninstall`.
  - **Guide mode:** Compact live environment header (version, capabilities, `[clean] policy`, soft-delete defaults, `[guard] mode`, DB readiness, current harness hook health; read-only, fail-open, zero network) by default on `brot skill view`, purely static on Layer 2 topic pages (`brot skill view <topic>`), and `--static` to suppress live state.
  - **Setup mode (amending `D-16` / `FR-HOOK-17`):** `doctor` and `hook` remain strictly read-only; explicit user-invoked `brot skill install` / `uninstall` writes thin skill stubs and clean direct hooks (OpenCode standalone `brot.js`, Antigravity `"brot"` group, Claude Code `settings.json` merge, Codex `hooks.json` merge) only when no `brot` plugin is installed for that harness, never edits Muse's Orca-owned `managed_hooks_path` or Borg One/Pi/DeepSeek Harness native hook configs (hands off to native plugin/config instructions), and always supports `--dry-run`, `--skill-only`, `--project`, `--harness`, `-f/--force`, and `-y/--yes`.
  - **Plugin cutover:** `bitrot-sanitation-skill` drops duplicated `references/*.md`, ships the Layer 0 thin `SKILL.md` stub, bumps `compat.toml` floor to `>=0.11.0, <0.12.0`, and retains safe fallback instructions for older binaries.
  - **Deferred:** JIT `brot skill view <topic>` pointers in `SessionStart` / `PostCompact` / `[guard]` output (keeps existing hook/clean snapshots untouched in P33).

**Out of Scope**
- Auto-invoking external marketplace CLIs (`claude plugin install`, `muse plugins install`) as subprocesses.
- Modifying `SessionStart` / `PostCompact` / `[guard]` hook output text.

### Tests & Tasks
- [x] [P33-T00] Save plan (`docs/plans/2026-12-18-p32-skill-command.md`), register in `PROJECTS.md`, and spin up worktree `../bitrot-sanitation-p32`
- [x] [P33-T01] Build core skill catalog, embedded Layer 0 stub, Layer 1 overview (≤100 lines), and 7 Layer 2 topic modules in `crates/core/src/skill/`
- [x] [P33-T02] Implement `brot skill view` (live header + `--static` + `--all` + fail-open) and `brot skill list` (`ls`) with `-o table|json|jsonl|name`, `CAPABILITIES` `"cli-skill-guide"`, clap command-drift test, size-budget test, and snapshots
- [x] [P33-T03] Build `SkillInstallPort`, `FakeSkillInstallPort`, pure plugin-aware reconciliation & JSON hook patching in `crates/core/src/skill/install.rs`, and atomic OS adapter `src/skill_install.rs`
- [x] [P33-T04] Wire `brot skill status`, `brot skill install`, and `brot skill uninstall` across all 8 harnesses (`claude-code`, `codex`, `muse`, `opencode`, `antigravity`, `borg1`, `pi`, `deepseek-harness`) with `"skill-setup"` capability, plugin-wins precedence, duplicate detection, native handoffs, `--dry-run`/`--force`/`--yes`/`--no-input`, and integration tests
- [x] [P33-T05] Amend `D-16`/`FR-HOOK-17` in `docs/requirements.md`, update `docs/design.md`, `CONFORMANCE.md`, `docs/setup.md`, `README.md`, and verify `just all`
- [x] [P33-T06] Cut over `smorinlabs/bitrot-sanitation-skill` (worktree `../bitrot-sanitation-skill-p32`) to thin `SKILL.md` wrapper, remove `references/*.md`, bump `compat.toml` to `>=0.11.0, <0.12.0`, add template parity tests, and update plugin docs
- [x] Regression Test Status
      2026-12-19, macOS arm64: updated after merging `origin/main` (`3def456`, DeepSeek Harness + schema v13) and Codex Astra 6.3 approvals.

### Deliverable
```sh
brot skill view                     # compact live-context overview + topic routing table
brot skill view cleanup             # focused static topic module
brot skill list                     # list progressive-disclosure topics
brot skill status                   # plugin-aware audit across supported harnesses
brot skill install --dry-run        # preview thin stub + clean direct hook install
```

### Automated Verification
- `make check`, `just all` (including clap command-drift test, size-budget test, `workspace_edges`, `cargo deny`, `no-tokio`) in `bitrot-sanitation`
- `just` / `uv` hook, OpenCode, Pi, DeepSeek Harness, and template-parity tests in `bitrot-sanitation-skill`

---

## [x] Project P34: Canonical PR resolution, hook coalescing, and exact-once delivery deduplication (schema v14; v0.12.0)
**Goal/Requirement**: Ensure repeated or differently spelled hook observations of the same real-world resource (pull requests, files, branches, worktrees) resolve to one canonical identity and are idempotent—never failing, never creating duplicate objects or noisy `register` rows, preserving original timestamps (`created_at`), incrementing a repeat counter (`seen_count` / `last_seen_at`), and preventing concurrent or retried hook deliveries from double-applying side effects.
- **Plans:** `docs/plans/2026-12-19-hook-resolution-and-idempotency.md` (Wave 1), `docs/plans/2026-12-19-hook-resolution-wave2.md` (Wave 2 + final dual-review hardening).
- **Schema v14 (`src/migrations/014_registration_idempotency.sql` + `rekey_v14_sqlite`, preserving DeepSeek Harness migration 13):**
  - Adds `objects.revision`, `objects.lifetime` (all pre-v14 objects initialized to `1`), `registrations.seen_count`, `registrations.last_seen_at`, `registrations.lifetime` (`0` for pre-v14 rows), `hook_events.delivery_key`, and partial unique index `hook_events_delivery_key`; `ROWS_FIT_FROM` remains `1`.
  - Shared frozen v14 PR canonicalizer and safe duplicate-PR merger (`crates/core/src/dbio.rs` + `src/dbio.rs`), preceded by strict full-schema import pre-validation (`validate_import_tables`) across both SQLite and `InMemoryStore`.
- **Canonical resolution & three-way key agreement:**
  - Single canonical PR URL parser (`https://`, lowercased host/owner/repo, RFC 5952 IPv6 validation, `:443` stripped unconditionally, `:80` stripped on `http://`, `www.github.com` → `github.com`, no trailing paths/query/fragment/leading zeros/`+` signs) shared across `register`, `guard`, `close`, and `blocker`.
  - Transport-port stripping (`ssh`, `git`, `git+ssh`, SCP including `git@[::1]:o/r.git`, `ssh.github.com` → `github.com`), `gh api --hostname` normalization, and three-state shell `GH_REPO`/`GH_HOST` tracking (with unreachable-command isolation, assignment-only conservatism, and `unset` hygiene).
- **Exact-once delivery deduplication & narrow hook coalescing (amending `FR-OBJ-10` / `FR-OBJ-11`):**
  - Tool-call `call_id` extraction across all 8 harnesses (Claude Code, Codex, Muse, OpenCode, Antigravity, Borg One, Pi, DeepSeek Harness) with a versioned pre-normalization FNV-1a invocation fingerprint (zero raw payload persisted, `H1`) and transactional `delivery_key` check (`DuplicateDelivery`, suppressing `after_commit`, omitting `pending` background events).
  - Narrow hook-only coalescing on `(session_id, source = Hook, origin, lifetime)` for live unquarantined objects without notes/blockers (`seen_count += 1`, monotonic `last_seen_at >= created_at`, `objects.revision += 1`, rendered as `(×N, last seen <ts>)`), plus terminal PR non-revival for `Source::Hook`.
- **Protected collision safety & CAS concurrency guards:**
  - Canonical-PR alias fallback when `meta['rekey.v14'].skipped_collisions > 0`: refuses ambiguous live `register` and direct `object clean` (`BROT508`), protects all aliases in `guard`, defers auto-close, unblocks cleanly once the duplicate alias is marked cleaned (including direct cleanup of a surviving non-canonical alias), and auto-clears in `doctor --fix` once zero non-canonical PR rows remain.
  - Pre-probe `(object_id, revision)` CAS on locally verified hook closes (`branch`, git-verified `worktree`) and on all four `reconcile` write paths plus `BackoffOp` scheduling, reporting `ReconcileReport.superseded` and guarding background cadence stamps.

**Out of Scope / Deferred**
- Narrowing protected collision checks to live-only quarantine/backup rows, rewriting embedded IDs inside `action_log.detail` JSON, bounded `hook_events` retention GC, and indexed local-registration provenance lookup (documented in Wave 2 plan).

### Tests & Tasks
- [x] [P34-T01] Wave 1 plan, dual adversarial plan review (Claude + Codex), canonical PR/branch/worktree key unification, migration v14 schema + rekey/merge, exact-once `delivery_key`, narrow hook coalescing, CLI rendering `(×N, last seen <ts>)`, and doctor non-canonical PR reporting
- [x] [P34-T02] Wave 2 dual-review hardening: `objects.lifetime` / `registrations.lifetime`, strict validation-evidence merge rules, blocker floor retirement + stale satisfied blocker reopening, three-state `GH_REPO`/`GH_HOST`, two-stage raw/canonical in-event dedup, reconcile `superseded` + cadence guard, 4,500-case PR matrix, `hook_evals` & `store/contract` regressions
- [x] [P34-T03] Final dual-review (Claude + Codex) resolution & `origin/main` integration: preserve DeepSeek migration 13 and promote idempotency to migration 14 (`callId` on DeepSeek), tighten B02 validation predicate, MA01 unverified `CleanHook` coherence, MA02/MI01–MI04 full pre-validation & oldest-first `object_links` parity, MA03/MJ1/m4 direct-clean refusal & full recovery path, MA04/MJ2/m1/n6 standalone `GH_HOST` & unreachable-command shell fixes, MA05 legacy `lifetime = 1` boundary, MA06 hook-close revision CAS, MA07 pre-normalization invocation fingerprint, MI05 `BackoffOp` revision CAS & deferred-local classification, MI06 IPv6/MCP/hostname normalization, `proptest!`, full 3-way parity, and docs (`requirements.md`, `design.md`, `hook-contract.md`, `PROJECTS.md`)
- [>] [P34-T04] Follow-up (deferred from PR #82 review → moved to `P37`): per-candidate partial delivery receipts / deferred work tracking when one candidate in a multi-candidate hook event is temporarily skipped by an active claim (`BROT508`), allowing deferred retry after claim release without replaying already-committed candidates
- [>] [P34-T05] Follow-up (deferred from PR #82 review → moved to `P37`): deferred re-verification queue for verified local-branch hook closes refused by the pre-probe `(id, revision)` CAS guard when the tracked row mutates concurrently during gather-time probing

### Automated Verification
- `cargo fmt --all --check`, `just all`, `just check-no-sqlite`, and `just test-slow` pass across the full workspace

---

## [?] Project P35: Just-in-time `brot skill view <topic>` pointers in hook and refusal output (version not assigned)
**Goal/Requirement**: Append concise, targeted `brot skill view <topic>` pointers to `SessionStart`, `PostCompact`, `[guard]` pre-tool warn/block messages, and `brot object clean` refusal hints so agents (especially in hooks-only / standalone setups or right after compaction) jump straight to the exact Layer 2 guide module on demand.
- **Origin:** Deferred from P33 (`v0.11.0`, `docs/plans/2026-12-18-p32-skill-command.md`) to keep existing hook/clean `insta` snapshots untouched during the initial `brot skill` cutover. *(P34 is reserved by PR #82.)*
- **Open questions:**
  - Which exact surfaces earn a pointer without adding noise (`[guard]` warn/deny → `cleanup`, `BROT502`/`BROT503`/`BROT504`/`BROT505` refusals → `cleanup`, `SessionStart`/`PostCompact` with open blockers → `blockers`, uninitialized DB → `degraded-modes`)?
  - Should pointers stay behind a short fixed footer token or only appear when `brot` detects a hook/agent context?

---

## [x] Project P36: Front-door `brot status`, `brot sweep`, and `brot check` registry (v0.12.0)
**Goal/Requirement**: Ship `brot status` (strictly read-only), `brot sweep` (policy-governed safe sweep with worktree→branch live re-evaluation and Rung 4 hardened remote-branch cleanup), and `brot check list|view` (read-only safety check registry `K101`–`K405`), backed by explicit validation provenance (`validation_reason`), `creation_sha`, `repo_common_dir`, Pushed ≠ Done fixes across local branches and worktrees, `B1` recursive build-cache allow-list checks, and a single shared auto-eligibility evaluator across `status`, `sweep`, and `object clean` (Stage 3 + Step 10b).
- **Plan:** `docs/plans/2026-12-19-p36-status-sweep.md`
- **Schema:** Migration 15 (`src/migrations/015_status_sweep_provenance.sql`, strictly additive nullable columns on `objects` + `objects_repo_common_dir` index, stacked cleanly above P34's Migration 14).
- **CLI Standard:** CLI Design Standard v1.4.15 (`standard` tier, Standard noun-verb profile; `CONFORMANCE.md`).
- **Locked owner design decisions (Q1–Q4 + follow-ups):**
  - **Provenance & Validation (`Q1 = Option 2`, amending `FR-OBJ-5b`):** explicit `validation_reason` (`hook-capture | unattributed | imported | recovered | revived`); `unattributed`, `imported`, `recovered`, `revived`, and hook-captured `file`/`directory` items (no `/tmp` exemption) stay strictly gated; zero-deletion auto-reconciliation for merged/closed PRs, confirmed-absent items, and already-deleted remote branches; 5-gate auto-eligibility for hook-captured creation-proving Git artifacts (`C102`/`C103`–`C105`/`C108`, positive end-of-life proof, disposal authority, `low` risk, reversible mode) evaluated by one shared evaluator across `status`, `sweep`, and `object clean` (Stage 3 + Step 10b), recording exact proof in `action_log` without flipping `needs_validation`.
  - **Safety Bar (`Q2 = Rung 4 Hardened + B1 + Local Merges`):** Pushed ≠ Done (`worktree_checks.rs`, `branch.rs` extended with `BROT504:pr-open` and end-of-life proof; detached HEAD and legacy branches without `creation_sha` fail safe to `review`; local merges require `tip != creation_sha && is_ancestor(tip, base)` + no open PR); caller `cwd` hard-stop (`BROT505`); worktrees swept before branches with live branch re-evaluation (`blocked by obj_X`); `B1` recursive build-cache allow-list (`target/`, `node_modules/`, `.venv/`, `__pycache__/`, `.build/`, `.DS_Store`, project config tighten-only; `.env*`/`*.sqlite*`/`*.db`/`*.pem`/unknown always block into `Data at risk`); Rung 4 remote-branch deletion hardened with default-branch stop, `>1` merged-PR guard, GitHub branch protection/rulesets check, protected-name globs, stacked-PR check, creation-proving/explicit registration gate, same-repo head identity + paginated PR lookup (refusing truncation), single `pushurl` verification, non-interactive SSH `BatchMode=yes` without clobbering `core.sshCommand`, `--local-only`, and `[sweep] remote-branches = "off"` (`UserOrSystemOnly`).
  - **Scope & Orphans (`Q3 = Option B + 3a`):** `Scope:` diagnostic header distinguishing `NOT REGISTERED (0 evaluated)` vs `0 outstanding`; agent sees D-21 + fork hint + same-repo footer and sweeps only own session + verified continuations + ended subagents (`scope.rs` stops incidental actions upgrading `inferred`-only links; agent `--session` is view-only, `BROT402` exit 4 on `sweep`); human TTY defaults to current Git common repo (outside Git requires `--repo`/`--session`/`--all`; `--all` sweep requires TTY confirmation) and sweeps no-live-owner objects after fresh liveness pass + in-tx recheck; `Unattributed` is report-only (`BROT402` exit 4 on `sweep`); `repo_common_dir` recorded going forward and derived for legacy rows with outside-repo count + `--all` hint.
  - **Front-Door CLI & Check Registry (`Q4`):** strictly read-only `brot status` (missing DB → exit 0; behind-schema DB → exit 5), policy-governed `brot sweep` (no `--force`/`--override`/`--force-agent`; `--offline`, `--local-only`, opt-in `--fetch` with `git fetch --no-prune`, `--fail-fast`, `raced` verdict exits 0), 4-state safety-direction checks (`pass | block | unknown | skip`) with bounded network concurrency and rate-limit circuit breaker, read-only `brot check list|view` (`K101`–`K405`), compact LLM-friendly `table` default (`--details`/`--explain <id>`) + JSON/JSONL/Name, updated `brot skill` guide, and `CAPABILITIES` tokens (`"status-sweep"`, `"check-registry"`).

**Out of Scope**
- Auto-fast-forwarding local `main` or running `git fetch` without explicit `--fetch`.
- Making safety checks in `brot check` configurable or disableable.
- Running cloud `--check-command` during `brot status` or `brot sweep`.

### Tests & Tasks
- [x] [P36-T00] Write `docs/plans/2026-12-19-p36-status-sweep.md` and register `Project P36` in `PROJECTS.md`
- [x] [P36-TS01] Wave 1 TDD tests: Migration 15 (`validation_reason`, `creation_sha`, `repo_common_dir`, `creation_proving`), store contract & export/import round-trip, `scope.rs` inferred-link non-upgrade on incidental actions, `[sweep]` config parsing & project-layer tightening guards, and `context::resolve_detailed` detection sources
- [x] [P36-T01] Implement Migration 15, provenance/creation metadata recording, `scope.rs` fix, `[sweep]` config section + `config view`, and `context::resolve_detailed`
- [x] [P36-TS02] Wave 2 TDD tests: `CHECKS` registry invariants (unique `K1xx`–`K4xx` codes/slugs, all 4 states documented, `RefusalKey` mapping) and `brot check list|view` (`table`/`json`/`jsonl`/`name`, zero DB open, `BROT301` on unknown ID)
- [x] [P36-T02] Implement `crates/core/src/checks.rs` (`K101`–`K405`) and `crates/cli/src/check.rs` (`brot check list|view`)
- [x] [P36-TS03] Wave 3 TDD tests: Pushed ≠ Done (`worktree_checks.rs`, `branch.rs` open PR & local merge past `creation_sha` & offline fail-closed), caller `cwd` hard-stop, `B1` recursive ignored-file allow-list (nested repo, unreadable entry, `.env`/`*.sqlite`/`*.db`/`*.pem`/unknown), Rung 4 remote-branch hardenings (default branch, `>1` merged PR, branch protection/rulesets, protected globs, stacked PRs, same-repo + truncation, multi-pushurl, SSH `BatchMode=yes` preserving `core.sshCommand`), and shared auto-eligibility evaluator across `status`/`sweep`/`object clean` (Stage 3 + Step 10b, proof in `action_log`, `needs_validation` preserved on restore)
- [x] [P36-T03] Implement hardened git/forge/fs checks, `B1` verifier, Rung 4 remote hardenings, and shared auto-eligibility evaluator
- [x] [P36-TS04] Wave 4 TDD tests: `brot status` strict read-only (missing DB exit 0, behind DB exit 5, in-memory liveness, zero DB/git writes, `--details`/`--explain`, `--offline`/`--local-only`, bounded concurrency & rate-limit circuit breaker) and `brot sweep` (agent/human/unattributed scopes, `--session` rules, `--all` TTY confirmation, `[clean] policy` matrix, `--fetch`, worktree→branch live re-evaluation + `blocked by obj_X`, `raced` exit 0, mid-exec error exit 1, `--fail-fast`, rejection of `--force`/`--override`/`--force-agent`, zero hook regression)
- [x] [P36-T04] Implement `brot status` and `brot sweep` core engine (`crates/core/src/service/status_sweep.rs`) and CLI (`crates/cli/src/status_sweep.rs`)
- [x] [P36-TS05] Wave 5 TDD & verification: `brot skill` guide tests (budget + clap snippet check), `CAPABILITIES` + snapshots, `CONFORMANCE.md`, `docs/design.md`, `docs/requirements.md` (§17 traceability), `README.md`, and full `make check` / `just all` / `just check-no-sqlite` / `just msrv` / targeted `just test-slow`
- [x] [P36-T05] Update `crates/core/src/skill/`, `CAPABILITIES`, documentation, and `CONFORMANCE.md`
- [x] [P36-T06] Follow-up (deferred from PR #86 review): require command-specific creation evidence (e.g., PreToolUse ref-existence snapshot or per-subcommand exit evidence) before setting `creation_proving = 1` on `Rule::GitBranch` (`C103`) inside compound shell commands like `git branch <existing>; true` where a trailing command masks `git branch`'s non-zero exit
- [x] Regression Test Status
      2026-12-19, macOS arm64 (branched from `origin/main` `73ac9bd`): `make check`, `just all` (`fmt-check`, `clippy --all-targets -- -D warnings`, `typecheck`, `nextest`, doctests, `cargo deny`, `no-tokio`), `just check-no-sqlite`, `just msrv` (Rust 1.96), `just test-slow-p05` (all 144 slow `p05` tests), and `hook_bench::slow::hook_latency_is_within_budget` all pass.

### Deliverable
```sh
brot status                         # strictly read-only, Scope: header + compact [K###] rows
brot status --explain obj_1         # expand all 4-state checks, evidence, and next action
brot sweep --dry-run                # preview identically to brot status
brot sweep                          # policy-governed safe sweep (reconcile -> worktrees -> branches -> remote)
brot check list                     # read-only K101-K405 check registry
brot check view K201                # full 4-state contract & RefusalKey mapping
```

### Automated Verification
- `make check`, `just all`, `just check-no-sqlite`, `just msrv`, and targeted `just test-slow` pass

---

## [?] Project P37: Hook partial-delivery receipts and CAS-close deferred re-verification (version not assigned)
**Goal/Requirement**: Preserve retryability for partially applied or revision-raced hook deliveries without double-applying already-committed work or reusing stale probe authority.
- **Origin:** Deferred from P34 (PR #82, `P34-T04` and `P34-T05`).
- **Scope candidates:**
  - Track per-candidate partial delivery state (or a deferred work queue) when one candidate in a multi-candidate hook event is temporarily skipped by an active clean claim (`BROT508`), allowing retry after claim release without replaying sibling candidates that already committed (`P34-T04`).
  - Add a deferred re-verification queue for verified local-branch hook closes refused by the pre-probe `(id, revision)` CAS guard when the tracked row mutates concurrently during gather-time probing (`P34-T05`).
- **Open questions:**
  - Should deferred work live in a bounded SQLite queue drained by `reconcile` / subsequent hooks, or per-candidate sub-receipts on `hook_events`?
  - What TTL or retry cap prevents stale deferred entries from resurrecting work after an operator has already intervened?

---

## [?] Project P38: Evaluate narrow `K301` policy for vendored `.venv/.../certifi/cacert.pem` CA bundles (version not assigned)
**Goal/Requirement**: Decide whether `B1` (`K301`, `fs.ignored-files-safe`) should keep `.venv/lib/python*/site-packages/certifi/cacert.pem` blocked under the hard-forbidden `*.pem` rule or add a tightly bounded regular-file exemption (analogous to `is_compiler_build_db` for SwiftPM/Xcode `.build/**/build.db` in `crates/core/src/clean/ignored.rs`).
- **Origin:** Live P36 dogfooding follow-up from PR #89 (`crates/core/src/config.rs::is_forbidden_stateful_name` matches `lower.ends_with(".pem")`; `crates/core/src/clean/ignored.rs::is_stateful_path` currently has no `.pem` exemption inside `.venv/`).
- **Scope candidates:**
  - Keep global `*.pem` hard-forbidden across user files, secrets, TLS keys, and arbitrary `.venv/` entries.
  - Evaluate whether a regular-file-only (`FileKind::File`, `O_NOFOLLOW`) path exemption for `.venv/lib/python*/site-packages/certifi/cacert.pem` (or similar well-known vendored public CA trust stores) meets `brot`'s fail-closed data-safety bar, or whether `*.pem` should stay unconditionally forbidden with an explicit user override / manual clean path.
- **Open questions:**
  - Is matching the path shape `.venv/lib/python*/site-packages/certifi/cacert.pem` sufficient, or should an exemption also verify file contents contain only public `BEGIN CERTIFICATE` blocks (refusing any `PRIVATE KEY` header)?
  - Should other Python venv layouts (such as Windows `Lib/site-packages`, `venv/`, or `conda` environments) and other vendored CA bundles (`pip/_vendor/certifi/cacert.pem`) be covered or intentionally excluded?
  - How frequently do real local Python worktrees hit `certifi/cacert.pem` in `brot status` / `brot sweep`?
- **Evidence (2026-12-20, the run that opened P41):** in the four Python Muse-migration worktrees that had a `.venv/` (`lost-sessions`, `py-launch-blueprint`, `repo-ffwd`, `hailwire`), `K301` blocked on `cacert.pem` (for example `.venv/lib/python3.13/site-packages/certifi/cacert.pem` in the `hailwire` worktree; that worktree also had `.hypothesis/`, which the pre-upgrade allow-list lacked). A `.venv/` on this machine holds two copies, `site-packages/certifi/cacert.pem` and `site-packages/pip/_vendor/certifi/cacert.pem` (checked in the `py-launch-blueprint` and `lost-sessions` main checkouts). Since P41, an explicit `brot object clean` of such a worktree refuses too (`BROT506:stateful-file`) until this project decides; `--override BROT506:stateful-file` clears it.

---

## [?] Project P39: Refresh dependents' stored status when a blocker object is cleaned (version not assigned)
**Goal/Requirement**: After `brot object clean <prereq>` succeeds, objects blocked by it through an `object-cleaned` blocker keep their stored `blocked` status, so the next `brot object clean <dependent> --dry-run` refuses with `BROT502` (stale status) until `brot blocker evaluate` runs or a real clean writes the correction. Remove that extra step without weakening FR-OBJ-4c.
- **Origin:** L8 `S02` closeout of the brot completion chain (2026-12-17, `brot 0.9.0`). After worktree `obj_57` was cleaned, `brot object clean obj_58 --dry-run` printed `error[BROT502]: obj_58: the stored status blocked is stale; it is active (no open blockers); dry run: nothing was written`. `brot blocker evaluate && brot object clean obj_58 --yes` then succeeded.
- **Current behavior is by design:** `docs/design.md` §9.1 ("A stale status refuses in a dry run too") and the dry-run branch of `crates/core/src/service/clean_fresh.rs`, which returns `BROT502` without writing. A code read of `origin/main` (`1e48a21`) found no step in `crates/core/src/service/clean*` that re-evaluates dependents' `object-cleaned` blockers after a clean. Not yet reproduced on `brot 0.11.0`.
- **Scope candidates:**
  - At the end of a successful clean, satisfy every open `object-cleaned` blocker that references the cleaned object and recompute its owner's stored status in the same transaction.
  - Or keep the clean narrow and let `--dry-run` plan against the freshly derived status, reporting the correction a real clean would write, instead of refusing.
- **Open questions:**
  - Does satisfying dependents' blockers inside the clean transaction conflict with the `close_verified = 'unverified'` rule that keeps dependents blocked until background verification confirms a close?
  - Should the fix cover only `object-cleaned` blockers, or every blocker kind the clean itself makes true (such as `path-absent`)?
  - Is refusing a `--dry-run` with `BROT502` still the right contract when brot's own clean caused the stale status, as opposed to an outside change?

---

## [x] Project P40: A/B-tested skill stub description, `clean` validate hint, and release v0.12.0 (v0.12.0)
**Goal/Requirement**: Ship the A/B-tested "Candidate v2" `description:` in both embedded skill stubs so organic cleanup requests route to brot instead of competing sibling skills, make the `object clean` local-merge refusal name its remedy, and cut `v0.12.0` (also releasing P34 schema v14 and P36 schema v15).
- **Evidence:** `bitrot-sanitation-skill` `evals/level2/live-scorecard.md` §6, "Candidate v2 Release Gate" (claude-code with competing `pr-merge-flow` / `session-loose-ends` distractors, 3 rounds × 8 scenarios × 2 arms). On this branch's build: v2 organic hits 12/12 vs 6/12 for the v0.11.0 description; 0/12 Mode D false triggers; 0 raw deletes (current description: 3 raw `git worktree remove` takeovers on `l2-a04`).
- **Stub description:** line 3 of `crates/core/src/skill/templates/skill_stub_cli.md` and `skill_stub_plugin.md`. Adds explicit cleanup triggers (worktree, branch, PR, cloud resource, session-created scratch file, post-merge cleanup) and excludes ordinary in-repo build/cache outputs (`dist/`, `target/`, `node_modules/`), which the rejected Candidate v1 over-triggered on.
- **Known gap (found in review after release):** v2 does not keep every action verb that `bitrot-sanitation-skill` `docs/requirements.md` CV-03 requires. It keeps record a blocker, clean up safely, and report outstanding objects; register survives only implicitly ("Track … in the brot registry"), check status only as "checking cleanup policy", and link sessions is absent. Restoring them in a re-gated v2.1 (brot `0.12.1`, plugin `0.5.1`) is tracked in `bitrot-sanitation-skill#37`.
- **Upgrade path:** the `v0.11.0` CLI stub's SHA-256 joins `HISTORICAL_CLI_STUB_SHA256` (`crates/core/src/skill/install.rs`), so existing `brot skill install` users upgrade without `--force` instead of getting `BROT503` "foreign or hand-edited". Plugin stubs stay recognized through `brot-managed-by: "plugin"`.
- **Validate hint:** both `creation_sha` refusals in `verify_local_merge_q2` (`crates/core/src/service/clean/pipeline.rs`) end with `run 'brot object validate <id>'`, matching `crates/core/src/clean/eligibility.rs`. Without it, agents that skipped `validate` read the refusal as an overridable risk and stopped to ask for `--force-agent`; live `l2-a01` passed 8/15 vs 5/15 per arm before the hint and 3/3 in both arms after it.

**Out of Scope**
- `bitrot-sanitation-skill` plugin `v0.5.0` (`SKILL.md`, `compat.toml` `>=0.12.0, <0.13.0`, scorecard): separate PR, merged right after this one because its CI builds brot from this repo's `main`.
- Sibling-skill delegation in `pr-merge-flow` / `session-loose-ends` (handled in `smorinlabs-skills`).

### Tests & Tasks
- [x] [P40-TS01] `p36_q2_clean_refusal_names_validate_for_unvalidated_hook_worktree` (`tests/p05/p36_status_sweep.rs`): a hook-captured worktree at `tip == creation_sha`, and the same row with `creation_sha` cleared, are refused with `run 'brot object validate <id>'`; validating only that worktree lets the dry-run plan it
- [x] [P40-TS02] `skill_install_upgrades_the_v0_11_0_cli_stub_without_force` (`tests/integration/cli_skill.rs`, fixture `tests/fixtures/skill/skill_stub_cli_v0.11.0.md`): the byte-exact `v0.11.0` CLI stub upgrades to the current stub without `--force`
- [x] [P40-T01] Add the `validate` hint to both `verify_local_merge_q2` `creation_sha` refusals
- [x] [P40-T02] Set the v2 `description:` in both stub templates and add the `v0.11.0` CLI stub digest
- [x] [P40-T03] Bump the workspace version to `0.12.0`
- [x] [P40-T04] `make check` and `just all` pass; merge via `pr-merge-flow`; tag `v0.12.0`; reinstall `~/.cargo/bin/brot`
      Merged as PR #94 (merge commit `c184805`); annotated tag `v0.12.0` on the merge commit, whose release builds passed on ubuntu and macOS; `~/.cargo/bin/brot --version` reports `0.12.0` (commit `c184805`). The companion plugin `v0.5.0` merged as `bitrot-sanitation-skill#36` (`ae422db`).
- [x] Regression Test Status (CI green on ubuntu, macOS, and msrv-floor 1.96 for PR #94 and on `main` at `c184805`)

### Automated Verification
- `make check` and `just all` pass
- `bitrot-sanitation-skill` `just test` (including `tests/parity.py`) passes against this build

### Manual Verification
- `brot --version` reports `0.12.0` after reinstall; `brot skill install --harness claude-code --skill-only` upgrades a `v0.11.0` CLI stub without `--force`
  Verified 2026-12-20 with the installed `0.12.0` binary against a throwaway `HOME` holding the byte-exact `v0.11.0` stub: exit 0, reported `updated`, and the result is byte-identical to `skill_stub_cli.md`.

---

## [~] Project P41: Refuse gitignored stateful files in explicit worktree cleans, plus `K301` override and allow-list follow-ups (version not assigned)
**Goal/Requirement**: An explicit `brot object clean` of a live worktree must not delete a gitignored `.env*`, `*.pem`, `*.db`, or `*.sqlite*` file silently. It raises an overridable refusal that names every such path, so the files git ignores are no longer an unconditional accepted loss when they hold state.
- **Origin (2026-12-20, brot 0.11.0 at `1e48a21`):** during the Muse-migration cleanup, a validated worktree in a scratch repro repository was cleaned by `brot object clean` under `[clean] policy = auto` at `risk: low`, and its gitignored `.env` was deleted. The archive capture kept only `manifest.json`. The `P36` `B1` gate (`K301`) runs only for `brot sweep` and for auto-qualified `needs_validation` objects; `FR-DEL-4` exempts explicit validated cleans on purpose, and owner decision D-B lists "the files git ignores" as an accepted loss.
- **E1 (`P41-T01`):** step 6 scans the step-6a walk of a live worktree plan for gitignored entries, and paths under gitignored directories, with a hard-forbidden stateful component (`is_forbidden_stateful_name`, the same rule and `.build/` compiler `build.db` exemption as `K301`). Any hit raises soft-risk `BROT506:stateful-file`, `selects_force = false`. Its evidence lists each path, cut at the first stateful component (a `.env/` folder is one entry). Symlinks are skipped, because brot unlinks only the link. A stateful file written after the plan is approved changes the walk, so step 10b already stops the clean with `BROT509` (`P41-TS05`).
- **E2 (`P41-T01`):** `K301` maps `BROT506:stateful-file`, so `brot check view K301` names a key that `--override` accepts. The `brot sweep` / auto-qualification hard `BROT506` (no override, first finding only) is unchanged.
- **E3 (`P41-T01`, `P41-T05`):** `brot status` and an explicit clean now agree on stateful files. They still differ on ignored entries that are only missing from `[sweep] ignored-allowlist`: status says `Data at risk`, while an explicit clean deletes them per D-B. That stays as designed until the owner decides `P41-T05`.
- **Blast radius (measured 2026-12-20, read-only `find`):** a Python `.venv/` holds two `cacert.pem` copies; the `node_modules/` folders sampled held almost none (one `.env.sample`); this repository's own `target/tmp/sandbox` held about 2,900 test `brot.db` files, so an explicit clean of a brot development worktree with a build in it now refuses. Whether the scan should skip allow-listed caches is `P41-T06`.
- **E5 (partly done on `main` already):** `DEFAULT_IGNORED_ALLOWLIST` already includes `.pytest_cache/`, `.hypothesis/`, `.mypy_cache/`, `.ruff_cache/`, and `.import_linter_cache/`. What remains is `P41-T03` and `P41-T04`.
- **Owner decision D-I** (confirmed 2026-12-20, `docs/design.md` §9.0): a D-B departure. Gitignored stateful files in a live worktree become overridable `BROT506:stateful-file`; ordinary ignored files remain an accepted loss.

**Out of Scope**
- Refusing explicit cleans on ignored entries that are merely missing from the allow-list (owner decision, `P41-T05`).
- The `certifi/cacert.pem` exemption (`P38`).
- Listing every finding in the `brot sweep` / auto-qualification hard error.
- The other checks that advertise a bare overridable code with no `--override` key: `K302` (`BROT505`), `K306` (`BROT509`), `K403` (`BROT503`).

### Tests & Tasks
- [x] [P41-TS01] An ignored `.env` in a validated worktree refuses with `BROT506:stateful-file` and stays on disk (`tests/p05/p41_stateful_ignored.rs`; failed on `main`)
- [x] [P41-TS02] A stateful file inside an ignored folder that is not on the allow-list is found, and the evidence lists every stateful path (failed on `main`)
- [x] [P41-TS03] `--force-agent --override BROT506:stateful-file --reason` clears the refusal and removes the worktree (failed on `main`)
- [x] [P41-TS04] Ordinary ignored files (`dist/`, `node_modules/`) still go with the worktree under D-B (passed on `main`; pins kept behavior)
- [x] [P41-TS05] A `.env` written after the claim stops the clean at step 10b with `BROT509` (passed on `main`; pins kept behavior)
- [x] [P41-TS06] `K301` maps a parseable, overridable key (`crates/core/src/checks.rs`; failed on `main`)
- [x] [P41-T01] Implement the step-6 scan (`crates/core/src/clean/sanity.rs`, `crates/core/src/clean/ignored.rs::stateful_prefix`), `RefusalKey::StatefulFile`, and the `K301` mapping
- [x] [P41-T02] Amend `FR-DEL-4`, `docs/design.md` (§6.2, §9.0 D-I, §9.2, the `BROT506` error row, traceability), the skill `cleanup` topic, and the P05 Deliverable slow test, which cleaned a worktree's ignored `.env` as the example of an accepted loss
- [ ] [P41-TS07] Tests for an additive allow-list key: a user `[sweep] ignored-allowlist` currently replaces the defaults, so a user who adds one cache silently drops the others
- [ ] [P41-T03] Add `[sweep] ignored-allowlist-extra` (extends the effective list; project layer stays tighten-only)
- [ ] [P41-T04] Decide and implement the `.hypothesis/` split: `.hypothesis/examples/` is Hypothesis's saved database of failing examples, not a pure cache. Also consider treating folders that carry a valid `CACHEDIR.TAG` as caches
- [ ] [P41-T05] Owner decision: should explicit cleans also refuse on ignored entries missing from the allow-list (full `status`/`clean` parity, reversing D-B for ordinary ignored files)?
- [ ] [P41-T06] Owner decision: should the step-6 scan skip allow-listed caches (`target/`, `node_modules/`, `.venv/`, …)? Skipping removes the `target/` test-database and `cacert.pem` refusals, but misses a real secret dropped inside a cache, which `K301` in `brot status` still flags
- [~] Regression Test Status
      2026-12-20, macOS arm64, re-run after merging `v0.12.0` (`c184805`): `make check`, `just all` (1601 tests), `just check-no-sqlite`, and `just msrv` (Rust 1.96) pass; `just test-slow-p05` passes 142 of 144. The two failures, `clean_pipeline::slow::r2n4_sigint_at_the_prompt_exits_130_at_once` and `r3_an_answer_that_is_not_yes_is_declined_and_writes_nothing` (Python pseudo-terminal prompt tests), also fail with the P41 source changes stashed. Open until `P41-T03`–`T06` land.

### Explicit cleanup output

- [x] Show `BROT506:stateful-file` as blocked or overridden. Name affected paths before confirmation and report irreversible exclusions after cleanup. See `tests/p05/clean_output.rs` for the worktree and local branch examples.
- [x] Add `object clean --details` to inspect the plan before confirmation and after execution. Keep dry runs complete and show proposed and verified preservation bundles separately.
- [x] Group paths by root and label Git force separately from brot overrides. Test terminal controls, color fallbacks, machine output and restoration with disposable repositories.
- [x] Let a human enter `d` at an `object clean` prompt to inspect the staged plan before deciding. Cover both confirmation policies, repeated inspection, incomplete answers and signals.
- [x] Report per-object outcomes, recovery, partial failures and skipped IDs within one invocation. Check 40-, 80- and 200-column terminals and verify structured output stays unchanged.
- The README, design and CLI help describe full inspection and compact results. The embedded cleanup topic names the `Permanent loss` section. Commands, refusal keys and machine formats used by hooks stay the same.

### Deliverable
```sh
brot object clean obj_1 --dry-run   # refusal: BROT506:stateful-file — .env, local/.env.production
brot object clean obj_1 --force-agent --override BROT506:stateful-file --reason "owner approved"
brot check view K301                # maps BROT506:stateful-file (overridable) and BROT506
```

### Automated Verification
- `make check`, `just all`, and `just test-slow-p05` pass

### Manual Verification
- On a scratch worktree with an ignored `.env`, `brot object clean <id> --dry-run` shows the refusal and `risk: soft-risk`, and the `.env` survives a clean without the override

---

## [?] Project P42: Phase 2 external `ObjectType` Provider Protocol and external `libbrot` C-ABI/FFI (version not assigned)
**Goal/Requirement**: Expose an external out-of-process `ObjectType` Provider Protocol (`brot-provider-*` binaries / JSON-RPC / WASM) and an external `libbrot` C-ABI/FFI stability guarantee, strictly gated behind concrete Phase 1 evidence per `docs/adr/0001-three-plane-state-and-libbrot-boundary.md` §4.
- **Origin:** Gated from Phase 1 (`Q1.A` / ADR-0001 §4, "The Otto Lesson" — no speculative plugin IPC or external FFI before concrete demand and in-tree trait proof). `P35` and `P37` remain separate `[?]` ideas.
- **Mandatory trigger gates before scoping:**
  1. **External `ObjectType` Provider Protocol:** At least **1 completed in-tree non-Git, non-filesystem `ObjectType` implementation** (for example, Lima sandbox VMs or Docker containers/volumes) MUST first ship and pass end-to-end tests, with verified evidence proving all six lifecycle verbs (`Discover`, `Fingerprint`, `CheckSafety`, `Snapshot`, `Delete`, `Restore`) inside the `ObjectType` trait boundary (after consolidating `Discover`, `Snapshot`, and `Restore` into `crates/core/src/types/mod.rs`).
  2. **External `libbrot` ABI:** Triggered ONLY once a concrete second embedder outside the `brot` CLI exists.
- **Open questions:**
  - Which transport and capability-handshake format (length-prefixed JSON-RPC over stdio vs. WASM component model) best preserves `brot`'s fail-closed safety guarantees without introducing a resident daemon?
  - Which subset of `libbrot` types should form the versioned C-ABI surface once a concrete second embedder arrives?

---

## [x] Project P43: Light everyday builds and a `debugging` Cargo profile (version not assigned)
**Goal/Requirement**: Keep `target/` small in everyday local builds, and keep full debug info one command away.
- **`dev`:** `debug = 0`. The cost is that backtrace frames show function names without file and line. The panic message itself still names the file and line.
- **`debugging`:** inherits `dev` and adds full debug info for this workspace's crates only. `split-debuginfo = "packed"` writes one `.dSYM` on macOS instead of leaving object files in `target/`.
- **CI does not change:** `.github/workflows/ci.yml` sets `CARGO_PROFILE_DEV_DEBUG: line-tables-only`, which overrides `dev`, so a green CI run does not cover `debug = 0`.
- **Measured (2026-12-22, macOS arm64, Rust 1.100.1, clean checkouts at `e64c792`):** `cargo nextest run --workspace --locked --no-run` leaves 1,433 MiB in `target/`, down from 2,247 MiB. `cargo build --profile debugging` leaves 1,120 MiB after 15 s.

**Out of Scope**
- New `just` recipes, a `profiling` profile, a pinned Rust version, and automatic cleanup of old builds.
- `packed` on Linux, which has not been tried here.

### Tests & Tasks
- [x] [P43-TS01] `dev_profile_is_light_and_debugging_profile_is_full` (`tests/integration/workspace_edges.rs`) pins both profiles; it failed before `P43-T01`
- [x] [P43-T01] Add the two profiles to the root `Cargo.toml`
- [x] [P43-T02] Document `--profile debugging` in the README's Development section
- [x] Regression Test Status
      2026-12-22, macOS arm64, Rust 1.100.1: `make check`, `just all` (1627 tests), and `just check-no-sqlite` pass. `just test-slow-p05` was not run.

### Deliverable
```sh
cargo build --profile debugging   # target/debugging/brot and brot.dSYM
```

### Automated Verification
- `make check` and `just all` pass

### Manual Verification
- `lldb target/debugging/brot` resolves functions in this workspace to source files and lines

## [x] Project P44: Optional mise and Flox setups (version not assigned)
**Goal/Requirement**: Let people who use mise or Flox install the development tools at pinned versions, and fail the checks when the version lists differ.
- **`mise.toml` and `.flox/`:** both list `just`, `cargo-nextest`, and `cargo-deny`. Both are optional, and every existing command works without them.
- **`just check-tool-drift`:** compares both lists, the Flox lock file, and the versions CI pins. It only reads files. It runs in `just all` and in CI's Linux `lints` job, and needs `python3`.

**Out of Scope**
- Installing Rust through mise or Flox, and running recipes or CI through either one.

### Tests & Tasks
- [x] [P44-TS01] `scripts/test_tool_drift.py` covers different, missing, inexact, and out-of-date versions
- [x] [P44-T01] Add `mise.toml` and the Flox environment
- [x] [P44-T02] Add `just check-tool-drift`, and run it in `just all` and CI
- [x] [P44-T03] Document both setups in the README's Development section
- [x] Regression Test Status
      2026-12-22, macOS arm64, Rust 1.100.1, tools from Flox: `make check` and `just all` (1627 tests) pass.

### Deliverable
```sh
flox activate            # or: mise install
just check-tool-drift
```

### Automated Verification
- `make check` and `just all` pass

### Manual Verification
- `flox activate` in a new clone finds all three tools

## [x] Project P45: Pinned Rust, build cleanup commands, and a `profiling` profile (version not assigned)
**Goal/Requirement**: Keep old build output from piling up in `target/`, and build everywhere with the same Rust.
- **`rust-toolchain.toml`:** pins Rust 1.100.1 for development and CI. The minimum supported version stays 1.96, and the `msrv-floor` job still checks it.
- **`just clean` and `just clean-all`:** remove brot's own output, or everything. They wait for a running build, delete only through `cargo clean`, and refuse a custom target folder without Cargo's `CACHEDIR.TAG` file.
- **`just hooks-install`:** turns on an optional `post-merge` hook that does what `just clean` does after a pull that changes the version. It skips the cleanup if a build is running.
- **`just doctor`:** reports the Rust version, the hook, the size of `target/debug`, and leftover worktrees. It changes nothing.
- **`just build <profile>` and the `profiling` profile:** release speed plus file and line numbers, for a profiler.

**Out of Scope**
- Cleanup after a branch switch: that hook would run the commands of the branch you switch to.
- Copying build output into a new worktree: see P46.

### Tests & Tasks
- [x] [P45-TS01] `scripts/test_clean_target.py` covers what is kept, a custom folder without Cargo's tag, a running build, and `just doctor`; it failed before `P45-T02`
- [x] [P45-TS02] `dev_profile_is_light_and_debugging_profile_is_full` also pins `profiling`
- [x] [P45-T01] Pin Rust 1.100.1 and use the pin in CI
- [x] [P45-T02] Add `scripts/clean_target.py`, `scripts/doctor.py`, `lefthook.yml`, and the commands
- [x] [P45-T03] Add `lefthook` to `mise.toml` and the Flox environment
- [x] [P45-T04] Document the commands in the README's Development section
- [x] Regression Test Status
      2026-12-22, macOS arm64, Rust 1.100.1: `make check`, `just all` (1634 tests), and `just msrv` pass. A clean `just all` leaves 1,982 MiB in `target/debug`, and `just clean` takes that to 433 MiB.

### Deliverable
```sh
just doctor
just clean
```

### Automated Verification
- `make check` and `just all` pass

### Manual Verification
- After `just hooks-install`, a pull that changes the version prints "The project version changed"

## [x] Project P46: Faster first build in a new worktree (version not assigned)
**Goal/Requirement**: `just seed-target <checkout>` copies the third-party packages compiled in another checkout of this repository, so a new worktree compiles only brot's own packages and any that differ.
- It copies the `dev` output only, and then removes brot's own packages from the copy, so the worktree always runs its own code.
- It refuses if this worktree already has a target folder, if the source is not a checkout of this repository or was never built, or if a build is running there.
- A failure part of the way through removes the unfinished copy, because Cargo would trust it.

**Out of Scope**
- Sharing one `target/` between worktrees: builds would wait for each other.

### Tests & Tasks
- [x] [P46-TS01] `SeedTargetSpec` in `scripts/test_clean_target.py` covers what is copied, every refusal, and a failed copy; it failed before `P46-T01`
- [x] [P46-T01] Add `scripts/seed_target.py` and `just seed-target`
- [x] [P46-T02] Document the command in the README's Development section
- [x] Regression Test Status
      2026-12-22, macOS arm64, Rust 1.100.1: `just all` passes. The first build of all tests in a new worktree took 15 s with the copy instead of 17 s, compiled 3 packages instead of 116, and used 1,159 MiB of new disk space instead of 1,357 MiB.

### Deliverable
```sh
just seed-target ../bitrot-sanitation
```

### Automated Verification
- `just test-scripts` and `just all` pass

### Manual Verification
- In a new worktree, `just seed-target <checkout>` and then `cargo build` compile only brot's own packages

## [x] Project P47: One-shot watches (version not assigned)
**Historical review findings.** The
[adversarial review](docs/reviews/2026-12-28-p47-watch.md) reproduced
cleanup while a session used a path alias and while a shell occupied the
private Git directory. The original P47 tasks below are complete.
P48 below covers these cases with regression tests and shared usage checks.

**Goal/Requirement**: Wait for a process exit, an explicit Brot session end or an unused directory. Deliver one authorized action after fresh checks. A process exit alone proves neither success nor permission to clean.
- Requirements: FR-STAT-5, FR-DEL-4, FR-CLOUD-7, OOS-6 and ADR-0001 §5.
- Keep the trigger, path and session conditions, action and expiry separate. Only an explicit runner evaluates them. Persist each claim before delivery. Never retry an ambiguous effect.

**Out of Scope**
- A daemon, scheduler, hook delivery, project-defined commands, remote deletion and automatic replay. Future triggers could observe blocker clearance or Git state.

### Tests & Tasks
- [x] [P47-TS01] Fake PID identity, isolated CLI, lifecycle, cancellation, expiry, read-only inspection, concurrency, restart and a real disposable shell
- [x] [P47-T01] Durable state, probes, read and write commands, bounded foreground and detached runners
- [x] [P47-TS02] Human-only callback approval, literal arguments, environment, timeout and result history
- [x] [P47-T02] Isolated callback adapter with fixed working directory and bounded output
- [x] [P47-TS03] Disposable Git pair, active sessions and shells, drift, approval and undo evidence
- [x] [P47-T03] Bind both targets, archive first and recheck before local branch backup and deletion
- [x] [P47-TS04] Registration and trigger checks, scoped refusals, deadlines and receipts
- [x] [P47-T04] Configurable preflight, reviewed exceptions and versioned delivery history
- [x] [P47-TS05] Reapproval, recovery and object status integration
- [x] [P47-T05] Inspect, review and approve without replaying attempted actions
- [x] [P47-TS06] Partial cleanup, retained claims, saved argument drift and complete link evidence
- [x] [P47-T06] Help, examples, safety boundaries and operational recovery
- [x] [P47-TS07] Check active-worktree guidance in help, skill routing, cleanup and end reports without creating a database
- [x] [P47-T07] Document session ownership, PID and directory checks, timing, recovery and the limits of the process scan. The companion stub loads this guide. Existing lifecycle hooks supply the inputs without a new payload or dispatch capability.
- [x] Regression Test Status

### Deliverable
```sh
brot watch create --pid 1234 --detach
brot watch list
```

### Automated Verification
- `make check` passed. All 22 focused watch tests passed with isolated state, repositories, fakes and disposable processes.
- `NEXTEST_TEST_THREADS=4 just all` passed locally on macOS with 1,804 tests passed, 148 skipped, 21 script tests and 3 documentation tests.
- The default parallel run exceeded an existing hook deadline. The isolated hook test and the four-worker run passed with the original deadline.
- After the documentation review, 35 focused checks passed. `NEXTEST_TEST_THREADS=4 just all` passed on macOS with 1,805 tests passed, 148 skipped, 21 script tests and 3 documentation tests. The separate adversarial reproductions remain outside the automated gate.

### Manual Verification
- A disposable pseudo-terminal approved a detached `/bin/cat` callback. The JSON event recorded an unknown exit status after the watched process exited with code 17. A second run left the receipt unchanged. The noninteractive and ambient-agent attempts were refused.

## [x] Project P48: Watch safety, observation and agent waiting
**Goal**: Close the [P47 review findings](docs/reviews/2026-12-28-p47-watch.md).
An agent can register one observation, wait for a bounded period and then
request a fresh cleanup preview. A timer never grants disposal authority.
Keep P47 approval, ownership, action and recovery boundaries.

- [x] [P48-TS01/T01] Reproduce and fix alias, private Git use, resume, final guard, incomplete probe and history problems
- [x] [P48-TS02/T02] Inspect path or object use and explain a saved watch without dispatch. Report session process evidence
- [x] [P48-TS03/T03] Combine triggers, observe objects, sample inactivity, deduplicate requests and support bounded waiting
- [x] [P48-TS04/T04] Native exit notification with safe fallback and cancellation, guidance and local verification
- [x] [P48-TS05/T05] Serialize competing scans for one watch ID. Test a named session resuming during the branch claim.
- [x] [P48-TS06/T06] Exercise Linux process exit and path probes in Lima. Handle a child whose parent has yet to collect its exit status. Preserve a hold for inaccessible live processes.

### Automated verification

- `make check` and focused tests passed. The first full run revealed concurrent probes observing a transient open resource. P48-TS05/T05 added the per-watch advisory lock while retaining the database claim.
- `NEXTEST_TEST_THREADS=4 just all` passed on macOS with 1,822 tests passed, 148 skipped, 21 script tests and 3 documentation tests.
- On Ubuntu 26.04.1 ARM64 in Lima, all 42 tests matching `watch` passed on four consecutive runs with four test threads. The last three runs used `cargo test --workspace --offline --locked watch -- --test-threads=4`. The three `hook_no_commands` tests also passed. These focused runs used Rust 1.100.1, a guest-only source snapshot verified against `9966be6`, isolated process and mount namespaces, and disposable repositories.

### Manual verification

- Linux reported a live open file as busy. A live process that denied inspection produced an unknown result and a held watch. After the process exited, a new inspection was clear. A separate test confirmed that an exited child could release the directory before its parent collected its exit code.
- In disposable linked worktrees on macOS, a one-second observer wait returned 124. When a shell changed directory but stayed alive, a later wait completed with both Git targets intact. A fresh native approval then produced `quarantined` for the worktree and `cleaned` for the branch.
- A second exercise used six simultaneous runners for each of ten isolated watches. Every busy sample waited. Each watch recorded exactly one delivery claim.
- Reviewed embedded skill routing, cleanup and end reports. The companion plugin loads the embedded guide. Its [hook contract](docs/hook-contract.md) needs no new payload or event. No plugin installation or changes to the companion repository.
- P49 covers [record-only lifecycle events](docs/watch.md#watch-a-recorded-decision) for a blocker clearing, a handoff completing and a verified merge.

## [x] Project P49: Record lifecycle events with one-shot watches

Observe new local evidence through `watch create` and the existing bounded
runner. A completed watch releases `watch wait`. Observation gives no
cleanup authority. Preserve FR-STAT-5 and OOS-6. Do not evaluate blockers,
run scripts or contact a forge from an observation.

- [x] [P49-TS01/T01] Bind one open blocker and distinguish automatic satisfaction from explicit resolution. Establish the object and action history checks shared by all three triggers.
- [x] [P49-TS02/T02] Match a new worker completion to the current assignment. Reject revoked, superseded and unrelated reports.
- [x] [P49-TS03/T03] Retain verified PR evidence on existing reconciliation. Require a matching repository, PR, reviewed commit and merge.
- [x] [P49-TS04/T04] Verify help, examples, agent guidance, hook boundaries, macOS and Linux behavior.

### Deliverable

[Wait for a recorded decision](docs/watch.md#watch-a-recorded-decision)
using `--blocker-cleared`, `--handoff-completed` or `--pr-merged`. These
standalone triggers complete once with a source action ID. The worker
can still be active and the worktree can still be busy.

Updated create help, the watch guide, machine-output examples, embedded
routing and the blocker, cleanup and end-report topics. The companion
skill reads those topics from Brot. Its [hook contract](docs/hook-contract.md)
explains why no new hook, payload or companion capability is needed.
An existing authorized reconciliation supplies PR evidence. Tests use a
fake forge, including the unverified hook close and verification path.

### Automated verification

- `make check`, 83 focused tests and `NEXTEST_TEST_THREADS=4 just all` passed on macOS. The full gate passed 1,833 tests, 3 doctests and 21 script tests. The default suite skipped 148 tests.
- On Ubuntu 26.04.1 ARM64 in Lima, `cargo test --offline --locked --no-fail-fast --workspace -- --test-threads=1` passed 1,831 tests and 3 doctests. These include 53 watch tests and 3 hook-boundary tests. All 21 Python script tests passed with the pinned Rust toolchain and a disposable rustup home.
- All 146 additional Linux tests passed separately. The 141 ordinary P05 slow tests and 4 slow integration tests ran as the guest user. The remaining P05 bind-mount test ran alone with a privileged launcher in private guest mount and PID namespaces because Ubuntu restricted unprivileged user namespaces. No system settings changed.
- The Linux test launcher used a fresh process group inside the PID namespace. An earlier parallel run saw a transient `Text file busy` on an existing command-adapter fixture. The full serial run passed with the original timeout.

### Manual verification

Six Linux runners raced to observe one blocker resolution in an isolated
registry. The saved history contained one `armed` entry and one `completed`
entry with the same source receipt on a later run. The disposable file
remained intact. No real PR, callback or cleanup target was involved.

---

## [x] Project P50: Reversible local Git preservation

Protect unique work and let verified deliveries follow normal retention.
See [the workflow](docs/local-preservation.md), FR-DEL-4a and FR-STAT-11.

- [x] P50-TS01/T01. Protect default branches and require an exact merged pull request head in sweeps.
- [x] P50-TS02/T02. Compare ordered commit trees and protect unmatched histories, including a reverted local experiment.
- [x] P50-TS03/T03. Verify independent recovery before removal. Exercise restore, crash recovery and protected retention.
- [x] P50-TS04/T04. Restrict terminal delegation to one worker and one local plan. Check revocation, expiry and drift.
- [x] P50-TS05/T05. Update CLI help, JSON receipts, README examples and the embedded cleanup topic. Existing skill routing already directs cleanup to this topic. The companion stub and automatic capture hooks require no change because this action is explicit.

---

## [x] Project P51: Clean folders that hold links pointing outside them (version not assigned)

Remove a worktree or directory that holds outside links with no override.
Delete or move only the links and never follow them. Amends FR-DEL-2.

- [x] P51-TS01/T01. Compare link targets before and after quarantine, hard delete, archive, backup-ref, Trash, another volume, purge and restore. Cover file, directory, dangling, relative, chained and deny-listed targets. See `tests/p05/clean_links.rs`.
- [x] P51-TS02/T02. List outside links in plan notes and passing `K303` evidence. Keep every other refusal.
- [x] P51-TS03/T03. Keep accepting `--override BROT506:escaping-symlink` in `object clean` and `watch create`, where it clears nothing.
- [x] P51-T04. Update the requirements, design, watch guide, README, check text, embedded cleanup topic and eval scenario.

---

## [x] Project P52: Credit the agent that is calling (version not assigned)
**Goal/Requirement**: When an agent runs inside another agent, credit what it does to its own session, or stop and ask. Never credit the agent that started it.
- **18 agents instead of 8:** `brot` reads the session variable of ten more agents: Goose, Cursor, GitHub Copilot, Grok Build, Kimi Code, Qwen Code, Hermes Agent, Kiro, Amp, and Factory Droid. Before, a Goose session inside Claude Code was credited to Claude Code.
- **No guess between several sessions:** reads about the caller's own session (`status`, `session report`, `object list`, `blocker list`, `reconcile --dry-run`) now stop with `BROT402`, as changes already did. Before, they answered for the agent that came first in a fixed list.
- **Declared sessions:** `brot` reads `PROGRAM_LINEAGE_APP` and `PROGRAM_LINEAGE_ID` from the [Program Lineage Protocol](https://github.com/smorinlabs/osc-7601-program-lineage), revision 0.2. When the outer agent declares its session, `brot` can tell which agent is calling and does not have to ask.
- **Background children** start without the session of the shell that started them, for all 18 agents.
- Requirements: FR-HOOK-5. Design: §10.2.

**Out of Scope**
- An inherited `BROT_SESSION`: it still wins, so an agent started from a shell that exports it is credited to that session. The README warns about it.
- Hooks: the payload already names the session.
- Hooks for the ten added agents.

### Tests & Tasks
- [x] [P52-TS01] `session_env` unit tests: the protocol's 11 published cases, declared programs with and without a terminal, and the harness of a declared session
- [x] [P52-TS02] `context` unit tests: several sessions give no session, and never `human` at a terminal
- [x] [P52-TS03] `cli_calling_session` binary tests: every agent is credited, a nested agent never counts as its parent, and which commands stop or run, and an agent without hooks can track and clean what it made
- [x] [P52-TS04] The refresh, reconcile, and auto-purge children act for no inherited session
- [x] [P52-T01] Add `crates/core/src/session_env.rs` and use it for the calling context
- [x] [P52-T02] Stop commands that need the calling session when there are several, and list the exact `BROT_SESSION` values, the one remedy that works for all of them
- [x] [P52-T03] Share one environment cleanup between the background children, including the watch runner
- [x] [P52-T04] Extend the test isolation lists, and update the design, requirements, README, setup guide, and skill topics
- [x] Regression Test Status
      2027-01-01, macOS arm64, with `main` at `e01a975` merged: `make check`, every `just all` recipe (1881 tests), `just msrv`, and `just test-slow-p05` (146 tests) pass. `just test` also passes in a shell that sets the variables of Goose, Cursor, and a declared Codex session. (The two `clean_pipeline::slow` terminal tests needed the real `python3` first on `PATH`. They fail the same way without this change where `python3` is a `mise` shim that refuses its configuration under a different `HOME`.)

### Deliverable
```sh
$ CLAUDE_CODE_SESSION_ID=c1 CODEX_THREAD_ID=x1 brot object list
error[BROT402]: multiple harness sessions are present
$ CLAUDE_CODE_SESSION_ID=c1 BROT_SESSION=codex:x1 brot object list
```

### Automated Verification
- `make check` and `just all` pass
- `just test` passes inside a shell that sets `PROGRAM_LINEAGE_APP`, `PROGRAM_LINEAGE_ID`, `GOOSE_TERMINAL=1`, `AGENT_SESSION_ID`, and `CURSOR_CONVERSATION_ID`

### Manual Verification
- Start one agent from another and run `brot session current` in the inner one: it names the inner session, or lists both variables

---

## [x] Project P53: Do not run a repository's filter commands in read-only reports (version not assigned)
**Goal/Requirement**: `brot status`, `brot session report` and the evaluation in `brot sweep` never run a `filter.<name>.clean` or `.process` command that a repository's own Git settings name.
- Filters from the user's global or system settings, such as Git LFS, keep working.
- When Git cannot compare any of the listed files without such a filter, `K101` is `unknown`, not `block`. Any other change still blocks.
- Requirement: FR-STAT-1. Design: §6.2, "`GitCli` rules".

**Out of Scope**
- `brot object clean`, its `--dry-run`, and the clean that a sweep starts: they run Git as it is configured.

### Tests & Tasks
- [x] [P53-TS01] `cli_status_filters` binary tests: local, worktree, included and submodule settings, the user's own settings, a file that needs the filter, and a filter name that cannot be turned off
- [x] [P53-T01] Add `crates/core/src/clean/git/repo_filters.rs` and use it in the read-only probe cache
- [x] [P53-T02] Update the requirements, design and README
- [x] Regression Test Status
      2027-01-01, macOS arm64: `make check`, every `just all` recipe (1916 tests), `just msrv`, and `just test-slow-p05` (146 tests, with the real `python3` first on `PATH`) pass.

### Automated Verification
- `make check` and `just all` pass

### Manual Verification
- In a worktree that `brot` tracks, set `filter.x.clean` to a command that writes a file, give a matching file a new timestamp, and run `brot status --all --details`: the worktree is listed with its `K101` result, and the file is not written. Plain `git status` does write it

---

## [~] Project P54: Show a session what it may have created (version not assigned)
**Goal/Requirement**: `brot session report` and `brot status` list the unregistered worktrees and branches that were created while one of the calling session's commands ran, with the command that registers each. `brot` asks and never registers them itself. First gap of issue #95.
- Design: `docs/plans/2027-01-02-possibly-yours-design.md`. Requirements: FR-STAT-1, FR-STAT-3.
- Two pull requests: the hook change first, then the list.

**Out of Scope**
- Automatic registration. In one real database it would have credited about one unrelated item in five to an innocent session.
- Files, cloud resources and pull requests, and the other two gaps in issue #95.

### Tests & Tasks
- [x] [P54-TS01] `hook_dispatch`: with the guard off, a `pre-tool` event names a known session or subagent, creates and changes no session, and prints nothing
- [x] [P54-TS02] `hook_bench`: the same event stays under 100 ms at the 95th percentile
- [x] [P54-T01] Store the known session of a `pre-tool` event while the guard is off
- [x] [P54-TS03] The list: script-created items, overlapping sessions, items made outside a command, registered items, missing times, and no change to the database or the repositories
- [x] [P54-T02] Add the list to `session report` and `status`, in table and JSON output
- [x] [P54-T03] Update the agent guide, requirements, design and README
- [x] Regression Test Status
