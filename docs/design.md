# `brot` design (T3b)

| Field | Value |
|---|---|
| Status | **Draft for review (2026-11-12).** Design only: no Rust code, no scaffold (Q22.A). |
| Inputs | `docs/requirements.md` (Final, amended by D-20, D-21, D-22), `docs/research/*.md`, `smorinlabs/rs-launch-blueprint` tag `v0.2.0` (merge commit `4deb25c8`), CLI Design Standard v1.4.14 via the `cli-standards` skill, T7 §10 (plugin-pattern research), T4 requirements draft 3 (companion skill). |
| Milestones | `PROJECTS.md` (P01–P06). Every requirement maps to a section and a milestone in §17. |
| Conformance | `CONFORMANCE.md` (seeded by `cli-standards` plan mode). |

This document says **how** `brot` meets `docs/requirements.md`. It never restates a requirement; it cites the ID. Where it departs from a blueprint decision cited by NFR-4, the departure and its reason are in §16.

---

## 0. Design decisions taken in this phase

| ID | Question | Decision | Where |
|---|---|---|---|
| Q22.A | What does this session produce? | Design and milestone plan only, through one PR. | — |
| D-20 (Q23.A) | How are object types made extensible? | One internal `ObjectType` trait that every built-in type implements, plus a contract test suite. The external loading method stays deferred (OOS-5). | §6 |
| D-21 (Q24.A) | Which objects does a session see by default? | Its own, plus those of its `continues` chain backward and its `spawned` subagents downward. A fork sees only its own, plus one hint line. | §7 |
| Q25.A | Which crate accesses SQLite? | `rusqlite` **0.41.1** with `bundled`, plus `rusqlite_migration` **2.7.0**. | §3, §4 |
| D-22 (Q26.A) | Which command surface? | Noun-verb canonical commands per CLI Design Standard R1.1. Requirement rows keep their IDs and text; §12.2 maps each spelling to its canonical path. | §12 |
| Q27.A | Milestone order? | Hooks (P04) before safe delete (P05). | `PROJECTS.md` |

Why `rusqlite` (Q25.A), for the record:
- It is synchronous, which R05 requires. R05's operative check is that no `tokio` appears in the default dependency tree.
- It bundles SQLite through its `bundled` feature (NFR-1a). The rusqlite README says `bundled` "uses a bundled version of SQLite".
- It adds no ORM layer.
- `sqlx` was rejected: its README calls it "Truly Asynchronous" and says users "must choose a runtime feature", which fails R05.
- `diesel` was rejected for its build cost, and because its query builder does not express the recursive scope query in §7.

The `rusqlite` version is pinned to 0.41.1, not 0.42.0. `rusqlite_migration` 2.7.0 requires `rusqlite ^0.41.0` (crates.io dependency data, read 2026-11-12). `rusqlite` 0.41.1 declares rust-version 1.89, which is under the blueprint MSRV floor of 1.96. Move to 0.42 when `rusqlite_migration` accepts it.

---

## 1. Architecture and module boundaries

### 1.1 Workspace (R02, minus the web package)

| Package | Directory | Role | May depend on |
|---|---|---|---|
| `bitrot-sanitation` | repo root | The facade and composition root, holding `[[bin]] name = "brot"` and every **production adapter**: `SqliteStore`, `SystemFs`, `GitCli`, `GhCli`, `SystemProcess`, `MacTrash`, `SystemClock`. It is the only place adapters are constructed (R01 F002). | `core`, `cli`, adapter crates (`rusqlite`, `trash`, …) |
| `bitrot-sanitation-core` | `crates/core/` | The domain: models, ports (traits), services, the `ObjectType` trait and the built-in types, hook payload normalization and recognizers, the sanity pass, the scope rules, and the `ErrorCode`/`Exit` catalog. It holds the shipped fakes (`InMemoryStore`, `FakeFs`, `FakeGit`, …) and the contract-test functions. | `serde`, `serde_json` (hook payloads are JSON values), `thiserror`, `shell-words`, `jiff` only. This allow-list is enforced by R02's `tests/workspace_edges.rs` and the `cargo-deny` bans. |
| `bitrot-sanitation-cli` | `crates/cli/` | The front end: `clap` derive grammar, rendering (`table`, `json`, `jsonl`, `name`), TTY detection, confirmation prompts, exit mapping. | `core` only |

The core never names `rusqlite`, `clap`, or a process API. A built-in type that runs `git` does so through the `GitPort` trait. That split is what lets the D-20 contract suite (§6.3) and the store contract suite (§3.6) run against fakes and real adapters alike.

### 1.2 Ports (R01 pattern: dyn-compatible `Send + Sync` traits, no `async fn`)

| Port | Production adapter | Used for | Network? |
|---|---|---|---|
| `Store` | `SqliteStore` (facade) | All persistence (§3) | no |
| `FsPort` | `SystemFs` | `lstat`, `realpath`, `read_link`, rename, copy, remove, volume ID (`st_dev`) | no |
| `GitPort` | `GitCli`: spawns the user's `git` with `-C <repo>` and argument vectors, never a shell | Repo detection, worktree state, merge and reachability checks, `fetch`, leased push-delete, backup refs | only `fetch` and `push` (NFR-2b) |
| `ForgePort` | `GhCli`: spawns `gh` | PR state, `gh pr close` | yes, on explicit commands and configured triggers only (NFR-2) |
| `CommandPort` | `SystemProcess` | User-supplied cloud check commands (FR-CLOUD-6/7), liveness probes (`ps`) | depends on the user's command |
| `TrashPort` | `MacTrash` (`trash` crate, macOS target only) | `trash` delete mode (FR-DEL-12) | no |
| `Clock`, `EnvPort` | `SystemClock`, `SystemEnv` | Timestamps; session and TTY detection (§10.2) | no |

Spawning `git` rather than linking `libgit2` keeps the binary to one bundled C library (SQLite). It also uses the user's own git config, credentials, and remote helpers, the same way FR-CLOUD-2 treats provider CLIs.

### 1.3 Request flow

Every command follows the same path:
1. `main` (facade) builds the adapters.
2. `cli::run(args, services, stdout, stderr)` parses arguments and resolves the calling context (§10.2).
3. A core service runs.
4. Rendering happens.
5. `main` returns an `ExitCode`.

The library writes to no process stream and installs no signal handler (R67 layering).

---

## 2. Domain model

| Concept | Identity | Notes |
|---|---|---|
| Object | `obj_<n>` (SQLite rowid); unique on (`type`, `locator_key`) (FR-OBJ-8) | Exports are told apart by `machine_id` (FR-HOOK-5b), so rowids need not be globally unique. |
| Registration | `reg_<n>` | One per (session, object, registration event). Trust is a property of the registration (FR-OBJ-5, 5a, 10). |
| Blocker | `blk_<n>` | Kind `checked` or `agent` (FR-OBJ-7a). |
| Session | `ses_<n>`; unique on (`harness`, `harness_session_id`) | Harness IDs are shown alongside. |
| Action | `act_<n>` | Append-only (FR-OBJ-11). |

**Locators (FR-OBJ-2).** Each `ObjectType` owns its canonicalization (§6.1). `locator_key` is the canonical form, serialized as one string; `locator_json` holds its fields.

| Type | Canonical locator | Example `locator_key` |
|---|---|---|
| `file`, `directory` | Absolute path, with the parent `realpath`-resolved and the final component not followed (so a symlink is registered as the link, not its target). As built (v0.2.1): an existing final component that is not an exact entry of its parent takes the spelling of the one parent entry with the same inode (on the parent's device). Because the match is by identity, the volume's own rules decide: on APFS `F.TXT` and `f.txt`, `STRASSE.TXT` and `straße.txt`, and NFD and NFC spellings of one name are each one object. The typed name is kept when the component is missing, when no entry or several entries (hard links) have its inode, when it is a mount point, and when the parent cannot be searched or listed. Still not covered: a hard-linked file typed in a non-stored spelling, and filesystems whose directory-entry inode differs from `lstat`'s (some overlay filesystems), which keep the typed name. | `file:/Users/s/tmp/out.csv` |
| `worktree` | `realpath` of the worktree root, plus the common git dir of its primary repo | `worktree:/Users/s/c/x-fix?repo=/Users/s/c/x/.git` |
| `branch` | Primary repo common dir + full ref; a remote branch adds the remote name and the remote URL. As built (v0.2.1): userinfo is stripped from a `scheme://` URL before it is stored; scp-style addresses and query strings are kept as git returns them. Existence of a remote branch is read from the local remote-tracking ref only (no network): present means exists, and the `BROT503` refusal from `object mark-cleaned` hints at `git fetch --prune <remote>`; absent means unknown. When the stored repository is missing, a remote branch is unknown, because it may still exist on the server. As built (P03 review, D1): a local branch is then unknown too ("the repository <dir> is missing"), not gone, because the repository may be moved aside or on an unmounted volume; `object mark-cleaned` still finishes on unknown | `branch:/Users/s/c/x/.git#refs/heads/fix` · `branch:/Users/s/c/x/.git#refs/heads/fix@origin=https://github.com/o/x.git` |
| `pr` | `https://<host>/<owner>/<repo>/pull/<n>`, lowercased host, no trailing parts | `pr:https://github.com/o/x/pull/12` |
| `cloud` | provider / account-or-project / region / resource type / resource ID (FR-CLOUD-1) | `cloud:gcp/my-proj/us-central1/run.service/api` |
| `custom` | subtype + caller-supplied exact string | `custom:fly-volume/vol_123` |

**Status (FR-OBJ-4).** One stored status, plus the `orphaned` and `needs_validation` flags. Transitions:

```
            register                     blockers all resolved
 (new) ─────────────► active ◄──────────────────────────────► blocked
                        │  ▲                                     │
          type checks   │  │ check fails / new blocker          │
          pass (doctor) ▼  │                                     │
                      ready ─── clean ──► cleaning ──┬──► cleaned   (hard, trash, worktree/branch/PR ops)
                                                     └──► quarantined ──purge──► cleaned
                                                                     └─restore─► active
 any status ──(object found missing by doctor/clean)──► gone
 active/blocked/ready ──(object update --status keep, validate --keep)──► keep   (never cleanable until unpinned)
 keep ──(object update --status active; agent or human only)──► active/blocked
```

`cleaning` is written by the stage-10 claim transaction (§9), before any effect runs. While an object is `cleaning`, writes that could change its plan refuse with `BROT508`. A crash therefore leaves `cleaning` behind; `brot doctor` reports it, and `doctor --fix` resolves it by the recovery rules in §8.3. `status_checked_at` and `status_reason` are written with every status change (FR-OBJ-4b). As built (v0.2.1): `status_checked_at` moves only on a status change or an existence check (`object mark-cleaned`); notes, links, blocker adds and a plain `object validate` move `updated_at` only. Pinning is allowed only from `active`, `blocked` or `ready`, and unpinning only from `keep`; any other current status refuses with `BROT503`, and `cleaning` with `BROT508`. Unpinning makes an object cleanable again, so it needs an `agent` or `human` caller (`BROT402`); pinning is open to every caller.

---

## 3. SQLite schema

### 3.1 Connection setup (every process, every connection)

| Statement | Why | Source |
|---|---|---|
| `PRAGMA journal_mode = WAL` | Readers do not block writers (NFR-STO-2). The mode persists in the file, so it is set once at create time: a connection that reads a mode other than `wal` converts the file under `migrate.lock` (§4), because the conversion returns `SQLITE_BUSY` without consulting `busy_timeout` when another process has the new file open (found by the P02-TS03 race test). | sqlite.org/wal.html: "readers do not block writers and a writer does not block readers" |
| `PRAGMA busy_timeout = 5000` | Waits up to 5 s for a lock instead of failing at once. As built (v0.2.1): a `busy_handler` with the same deadline replaces the pragma (which then reads 0), so SIGINT/SIGTERM can end the wait; the `migrate.lock` wait polls `try_lock` for the same reason. Hook processes override it to 250 ms (§5). | sqlite.org/pragma.html#pragma_busy_timeout |
| `PRAGMA foreign_keys = ON` | Enforces the references below. It is set before any transaction on every connection. | sqlite.org/foreignkeys.html: enforcement "must be enabled separately for each database connection"; pragma.html: it "is a no-op within a transaction" |
| `PRAGMA synchronous = FULL` | FR-SES-6 asks for durable writes. `NORMAL` is the common WAL pairing, but a commit under it "might roll back following a power loss or system crash". `FULL` adds one WAL sync per commit; the P04 latency benchmark (V1) measures what that costs on the hook path. | sqlite.org/pragma.html#pragma_synchronous |

WAL requires every process to be on the same host (sqlite.org/wal.html: "All processes using a database must be on the same host computer"). That is consistent with NFR-STO-1 and OOS-7/OOS-11. `brot doctor` warns if `brot.db` sits on a network filesystem.

### 3.2 Tables

All timestamps are UTC RFC 3339 text with milliseconds (`2026-11-12T09:14:03.120Z`), produced by `jiff`. That format sorts lexicographically and reads directly in exports.

```sql
CREATE TABLE meta (                 -- one row per key
  key   TEXT PRIMARY KEY,           -- 'machine_id' (UUIDv4, FR-HOOK-5b), 'created_at', 'created_by_version', 'prune_in_progress'
  value TEXT NOT NULL
) STRICT;

CREATE TABLE sessions (
  id                  INTEGER PRIMARY KEY,
  harness             TEXT NOT NULL CHECK (harness IN ('claude-code','codex','opencode','muse','other')),
  harness_session_id  TEXT NOT NULL,
  start_cwd           TEXT,
  start_source        TEXT CHECK (start_source IN ('startup','resume','clear','compact','fork','subagent','unknown')),
  transcript_path     TEXT,                         -- FR-SES-2, captured once
  harness_pid         INTEGER,                      -- hook parent PID at SessionStart (FR-HOOK-2)
  harness_pid_started TEXT,                         -- process start time, guards against PID reuse
  liveness            TEXT NOT NULL DEFAULT 'active' CHECK (liveness IN ('active','ended','presumed-dead')),
  liveness_checked_at TEXT,
  end_reason          TEXT,
  started_at          TEXT NOT NULL,
  ended_at            TEXT,
  last_event_at       TEXT,
  last_fyi_at         TEXT,                         -- FR-STAT-7 "since the session last saw them"
  UNIQUE (harness, harness_session_id)
) STRICT;

CREATE TABLE session_links (        -- FR-SES-3; direction is always src -> dst
  src         INTEGER NOT NULL REFERENCES sessions(id),
  dst         INTEGER NOT NULL REFERENCES sessions(id),
  kind        TEXT NOT NULL CHECK (kind IN ('continues','forked_from','spawned')),
  -- continues:   src = newer session, dst = the session it continues
  -- forked_from: src = fork,          dst = parent
  -- spawned:     src = parent,        dst = subagent
  link_source TEXT NOT NULL CHECK (link_source IN ('hook','inferred','human')),
  rule        TEXT NOT NULL,        -- e.g. 'payload.parent_session_id', 'same-process-clear', 'codex.session_meta.forked_from_id'
  created_at  TEXT NOT NULL,
  PRIMARY KEY (src, dst, kind),
  CHECK (src <> dst)
) STRICT;

CREATE TABLE objects (
  id                 INTEGER PRIMARY KEY,
  type               TEXT NOT NULL,                 -- ObjectType key (§6)
  subtype            TEXT,                          -- custom types
  locator_key        TEXT NOT NULL,
  locator_json       TEXT NOT NULL,
  status             TEXT NOT NULL CHECK (status IN ('active','blocked','ready','cleaning','quarantined','cleaned','gone','keep')),
  orphaned           INTEGER NOT NULL DEFAULT 0 CHECK (orphaned IN (0,1)),
  needs_validation   INTEGER NOT NULL DEFAULT 0 CHECK (needs_validation IN (0,1)),
  status_checked_at  TEXT NOT NULL,
  status_reason      TEXT NOT NULL,
  delete_command     TEXT,                          -- cloud: argv JSON, printed never run (FR-CLOUD-3)
  check_command      TEXT,                          -- cloud: argv JSON (FR-CLOUD-6/7)
  check_timeout_ms   INTEGER,
  created_at         TEXT NOT NULL,
  updated_at         TEXT NOT NULL,
  UNIQUE (type, locator_key)                        -- FR-OBJ-8 idempotency
) STRICT;

CREATE TABLE registrations (        -- FR-OBJ-5, 10
  id          INTEGER PRIMARY KEY,
  object_id   INTEGER NOT NULL REFERENCES objects(id),
  session_id  INTEGER REFERENCES sessions(id),     -- NULL for human / unattributed
  source      TEXT NOT NULL CHECK (source IN ('human','agent-requested','agent','hook','unattributed')),
  origin      TEXT NOT NULL,                       -- hook event name + recognizer rule, or argv
  created_at  TEXT NOT NULL
) STRICT;

CREATE TABLE notes (                -- FR-OBJ-3
  id INTEGER PRIMARY KEY, object_id INTEGER NOT NULL REFERENCES objects(id),
  session_id INTEGER REFERENCES sessions(id), body TEXT NOT NULL, created_at TEXT NOT NULL
) STRICT;

CREATE TABLE object_links (         -- FR-OBJ-6 depends_on
  src INTEGER NOT NULL REFERENCES objects(id), dst INTEGER NOT NULL REFERENCES objects(id),
  kind TEXT NOT NULL CHECK (kind = 'depends_on'), created_at TEXT NOT NULL,
  PRIMARY KEY (src, dst, kind), CHECK (src <> dst)
) STRICT;

CREATE TABLE blockers (             -- FR-OBJ-6 blocked_by, FR-OBJ-7*
  id                  INTEGER PRIMARY KEY,
  object_id           INTEGER NOT NULL REFERENCES objects(id),
  kind                TEXT NOT NULL CHECK (kind IN ('checked','agent')),
  condition           TEXT,          -- checked: 'pr-merged-or-closed','path-absent','branch-merged','object-cleaned','cloud-gone'
  reference           TEXT,          -- exact reference; required for checked, optional for agent
  text                TEXT,          -- agent: free-text condition
  state               TEXT NOT NULL DEFAULT 'open' CHECK (state IN ('open','satisfied','resolved')),
  -- satisfied = brot evaluated the condition true; resolved = marked by `blocker resolve`
  last_result         TEXT CHECK (last_result IN ('true','false','unknown')),
  last_evaluated_at   TEXT,          -- FR-STAT-8
  created_by_session  INTEGER REFERENCES sessions(id),
  resolved_by_session INTEGER REFERENCES sessions(id),
  resolved_note       TEXT,
  created_at TEXT NOT NULL, resolved_at TEXT,
  CHECK (kind = 'agent' OR (condition IS NOT NULL AND reference IS NOT NULL))
) STRICT;

CREATE TABLE quarantine_items (     -- FR-DEL-11, 14
  id INTEGER PRIMARY KEY, object_id INTEGER NOT NULL REFERENCES objects(id),
  original_path TEXT NOT NULL, quarantine_path TEXT NOT NULL,
  method TEXT NOT NULL CHECK (method IN ('rename','copy-verify-delete')),
  state TEXT NOT NULL CHECK (state IN ('pending','held','abandoned','restored','purged')),
  created_at TEXT NOT NULL,         -- the stage-10 claim; the row exists before the move (§9)
  moved_at TEXT, closed_at TEXT
) STRICT;

CREATE TABLE hook_events (          -- FR-HOOK-9 "last event seen"; T4 DEP-13
  id INTEGER PRIMARY KEY, session_id INTEGER REFERENCES sessions(id),
  harness TEXT NOT NULL, event TEXT NOT NULL, outcome TEXT NOT NULL CHECK (outcome IN ('ok','ignored','error')),
  plugin_version TEXT, received_at TEXT NOT NULL
) STRICT;

CREATE TABLE action_log (           -- FR-OBJ-11, append-only
  id           INTEGER PRIMARY KEY,
  ts           TEXT NOT NULL,
  action       TEXT NOT NULL CHECK (action IN (
                 'register','update','link','note','blocker-add','blocker-resolve','blocker-evaluate',
                 'validate','clean','clean-manual','restore','purge','adopt','override',
                 'check-run','doctor','doctor-fix','import','prune')),
  object_id    INTEGER REFERENCES objects(id),
  session_id   INTEGER REFERENCES sessions(id),
  harness      TEXT,
  trust        TEXT NOT NULL,
  hostname     TEXT NOT NULL,
  machine_id   TEXT NOT NULL,
  os_user      TEXT NOT NULL,
  brot_version TEXT NOT NULL,
  detail       TEXT NOT NULL DEFAULT '{}'           -- JSON: reason, override flags, check exit code, etc.
) STRICT;

CREATE TRIGGER action_log_no_update BEFORE UPDATE ON action_log
  BEGIN SELECT RAISE(ABORT, 'action_log is append-only'); END;
CREATE TRIGGER action_log_no_delete BEFORE DELETE ON action_log
  WHEN (SELECT value FROM meta WHERE key = 'prune_in_progress') IS NULL
  BEGIN SELECT RAISE(ABORT, 'action_log is append-only'); END;
-- Migration 2 (v0.2.1): REPLACE deletes the old row without firing delete
-- triggers, so refuse an insert onto an existing positive ID. An
-- auto-assigned ID reads as -1 in a BEFORE INSERT trigger, hence the guard.
CREATE TRIGGER action_log_no_replace BEFORE INSERT ON action_log
  WHEN NEW.id > 0 AND EXISTS (SELECT 1 FROM action_log WHERE id = NEW.id)
  BEGIN SELECT RAISE(ABORT, 'action_log is append-only'); END;
```

The action-list extension beyond FR-OBJ-11's ten names covers other requirements that must be logged:
- `validate` (FR-OBJ-5b);
- `blocker-evaluate`, for evaluations that change state (FR-STAT-8);
- `override` (FR-DEL-9);
- `check-run` (FR-CLOUD-7f);
- `doctor` (FR-STAT-9);
- `purge` (FR-DEL-11);
- `import`, `prune` (NFR-STO-4/7).

FR-OBJ-11's ten names are a subset, unchanged.

### 3.3 Indexes

`registrations(object_id)`, `action_log(session_id, object_id)`, `action_log(object_id, ts)`, `blockers(object_id, state)`, `session_links(src, kind)`, `objects(status)`.

Migration 3 (schema v3, P03 review) adds `notes(object_id)`, `object_links(dst)`, and `quarantine_items(object_id)`. Deleting an `objects` row makes SQLite check every foreign key that points at it, once per row, and without these indexes that check scans the child table, so `db prune` of N objects among N survivors was quadratic under the write lock. Every foreign-key child of a table `db prune` deletes from is now found by an index; `tests/db_sqlite.rs` checks this with `EXPLAIN QUERY PLAN`, reading the columns from the schema. The current schema version is 3.

### 3.4 Trust is derived, never stored twice

An object's trust is `max(registrations.source)` under the order `human > agent-requested > agent > hook > unattributed` (FR-OBJ-5a). `needs_validation` is set when every registration is `hook` or `unattributed`, or when an `unattributed` registration is the only non-hook one (FR-HOOK-5). It is cleared by `object validate` or by an explicit `agent`/`human` registration (FR-OBJ-5b). Both effects are written in the same transaction as the registration. As built (v0.2.1): the flag is set when a `hook` or `unattributed` registration *creates* the object or revives a `cleaned` or `gone` one; a later such registration on a live object leaves it unchanged, so a validated object stays valid. Re-registering a `cleaned` or `gone` object makes it `active` again. `object validate` needs an `agent` or `human` caller; `hook` and `unattributed` get `BROT402`.

### 3.5 Writers keep status current (FR-OBJ-4a)

Each service method that records a fact recomputes the affected objects' status with one pure function, `derive_status(facts) -> (status, reason)` in core. It writes the result in the same transaction. `brot doctor` and `brot object clean` call the same function with fresh facts (§8.3, §9). One function means stored and recomputed status cannot drift by construction. Only their inputs can differ, and that difference is exactly what `doctor` reports.

### 3.6 Store contract tests

`assert_store_contract(make: impl Fn() -> S)` in core runs every `Store` behavior against both `InMemoryStore` (the shipped fake, R01 F013) and `SqliteStore` on a temporary file. The suite includes:
- the D-21 scope walk (§7);
- idempotent registration;
- the append-only refusal;
- trust derivation.

A `proptest` (R33) generates random session-link graphs and asserts that both stores return identical scopes.

---

## 4. Migrations (NFR-STO-3)

- **Mechanism.** `rusqlite_migration::Migrations` with a `const` list of `M::up(...)` SQL steps embedded in the binary. The schema version is SQLite's `PRAGMA user_version`, which `rusqlite_migration` manages. Steps are forward-only: no `down` SQL is shipped.
- **Transactions.** `Migrations::to_latest` applies pending steps inside one `rusqlite` transaction and sets `user_version` before committing. The source shows `let tx = conn.transaction()?` … `set_user_version(&tx, target_version)?`, at `rusqlite_migration/src/lib.rs`, read 2026-11-12. That transaction is deferred, so `brot` does not rely on it for mutual exclusion; the lock file below provides it.
- **Sequence.** Any command except `brot hook …` and a report-only `brot doctor` (FR-STAT-9 writes nothing) runs this sequence when `pending_migrations(conn) > 0`:
  1. Take an exclusive advisory lock on `<data>/brot/migrate.lock` with `std::fs::File::lock` (safe std API, stable since Rust 1.89).
  2. Re-read `pending_migrations`. If it is now 0, another process migrated, so unlock and continue.
  3. Back up with `VACUUM INTO '<data>/brot/backups/brot-v<from>-<ts>-<pid>.db'`. SQLite documents that the output "is a consistent snapshot of the original database" and that the target must not already hold content. The PID in the name keeps names unique. `VACUUM` cannot run inside a transaction, which is why the backup comes before `to_latest`, under the file lock instead.
  4. Run `to_latest`, then unlock.

  The backup is taken whenever a step is pending, including on a fresh install, where it is an empty `brot-v0-…` file; that is what makes "backup exists before the step" testable with one migration.

  If the backup fails, the migration does not run, and `brot` exits 1 with `BROT104`. `brot doctor` without `--fix` reports "schema behind (v N → v M)"; `brot doctor --fix` migrates.
- **Hooks never migrate.** A migration plus backup cannot fit FR-HOOK-6/7. A hook that finds a pending migration, or cannot take the lock without waiting (`File::try_lock`), records nothing. It logs `schema-behind` and exits 0 (fail-open, FR-HOOK-8). As built (P04-T04), amended: the session-start context does not mention it. A hook that cannot use the database has no stored rows to render, and FR-STAT-7 says nothing but the session's blockers appears; `hook.log` and `brot doctor` report the schema state, and the next ordinary command migrates.
- **Newer file, older binary.** If `user_version` is ahead of the binary's list, every command refuses with `BROT501` (exit 5). The hook path fails open. Downgrades are never attempted.
- **Tests.** Each migration ships with a fixture database at the previous version, plus an `insta` snapshot of the resulting `sqlite_schema`. A race test starts two migrating processes and asserts that exactly one backup is written and both succeed.

---

## 5. Concurrency model (NFR-STO-2)

- **Short write transactions.** Every write uses `BEGIN IMMEDIATE`, which "causes the database connection to start a new write transaction immediately" (sqlite.org/lang_transaction.html). Lock contention therefore surfaces at `BEGIN`, where `busy_timeout` applies. A deferred transaction that reads first and then writes can instead fail mid-transaction. The same page says that when another connection "is already in the process of modifying the database, then upgrading to a write transaction is not possible and the write statement will fail with SQLITE_BUSY".
- **No network or process I/O inside a transaction.** Services gather facts first (git, `gh`, filesystem, check commands), then open a short transaction to record them. The status re-check inside `object clean` (§9) follows the same rule: evaluate, then write.
- **Hook budget.** A hook process sets `busy_timeout = 250` ms. If the lock is not obtained in time, the event goes to the fail-open log and the hook exits 0 (FR-HOOK-8). A contended write lost from a hook is acceptable, because hooks are an aid (FR-OBJ-5d) and `doctor --discover` reconciles (FR-STAT-3). As built (P04 review): the whole hook run also has a 1 s deadline (the §10.1 `session-start` budget, about four times the busy wait plus the measured run); a watchdog exits 0 when it passes.
- **Background evaluation (FR-STAT-6).** The session-start hook first writes the cached FYI. It then spawns `brot blocker evaluate --session <id> --trigger session-start` detached, using `std::process::Command` with `process_group(0)` (a safe Unix API, so it complies with R06 `unsafe_code = "forbid"`) and null stdio. The child is an ordinary short-transaction writer.

  As built (P04-T04), `RefreshPort` in core, `SpawnRefresh` in `src/refresh.rs`:
  - **When.** After the session-start commit (`after_commit`), only when `session-start` is in `evaluate.triggers` (read from the configuration for the event's directory; an unreadable configuration means no refresh) and the session's D-21 scope has an open or `satisfied` checked blocker on an object that evaluation covers. Otherwise no process is started, so no network call happens that the configuration did not ask for (NFR-2).
  - **What.** The same binary (`std::env::current_exe`): `brot blocker evaluate --session ses_<n> --trigger session-start`. `--trigger session-start` requires `session-start` in `evaluate.triggers` (`BROT203` otherwise), whatever `on-demand` says. It runs the ordinary evaluation path (`evaluate_timed`, `record_timed`): unknown never satisfies, each result carries its own check time, and the caller's session is resolved read-only.
  - **Detached.** `process_group(0)`, working directory `/` (review X1: no project file is read from the hook's directory; nothing the refresh reads can come from a project file, §13); stdin is the lock file below, stdout and stderr are null. The child inherits any descriptor the harness left open without close-on-exec; brot cannot close them without `unsafe`. Because the child runs in `/`, the hook passes it the path-valued settings it resolved, as absolute paths (review X5): `BROT_DB` always (the database the hook opened), `BROT_CONFIG` as the absolute path of the file the hook read for it (a relative `BROT_CONFIG` is read against the payload's `cwd`, or the hook's own directory when the payload has none; P08-T01) and not at all when the hook read none, and `HOME` when relative. `blocker evaluate --trigger session-start` never creates a database: the guard is on the path it would open, `BROT_DB` or else the default (P08-T02), so run by hand without `BROT_DB` it evaluates the default database and prints its results. When no file is there it logs `background refresh skipped: no database at the path the hook used`, prints `warning: no database at <path>; nothing evaluated, and none created` on stderr, and exits 0 (as report-only `doctor` does for a missing database) before opening anything. The hook sets `BROT_HOOK_REFRESH=1` for its child. Only with that marker does the command write to `hook.log` (its warnings, the skip line above, the deadline line and `background refresh failed: <code>`); a run by hand writes nothing there and creates no state directory. Its warnings (no paths) also go to stderr, which is null for the child, so a run by hand sees them. A failure is appended to `hook.log` as `background refresh failed: <code>`, with no message, because messages can carry configuration paths.
  - **Bounded.** Each `gh` call stays under its 30 s bound. At 120 s (`REFRESH_DEADLINE`) a watchdog thread in the child logs `background refresh reached its deadline` to `hook.log` and sets the expiry flag (`ForgePort::expired`), which is not an interrupt (review X2): the `gh` call in flight is killed and dropped, no further check starts, the results gathered so far are recorded with their own check times, `background refresh deadline: N checked, M left for the next refresh` is logged, and the child exits 0. Checks run never-evaluated first, then oldest `last_evaluated_at` (then network before local, then ID), so repeated refreshes make progress. A real SIGINT or SIGTERM keeps the rule of §8.2: nothing is written, exit 130/143. If the child still runs 5 s after the deadline, it exits 143. A debug build takes `BROT_REFRESH_TEST_DEADLINE_MS` in place of the deadline, for the test. The child stays in the harness's session (no `setsid`, which needs `unsafe`); only its process group differs.
  - **No pile-up.** One lock file per session, `$XDG_STATE_HOME/brot/refresh/ses_<n>.lock`, is taken with `File::try_lock` before the spawn. When the lock is held, no child starts. The locked file becomes the child's stdin, so the child holds the lock until it exits, and no gap exists between the check and the run. The guard is per session ID, not per scope: after `/clear` the continuing session can refresh the same blockers while the earlier session's refresh runs. Lock files are left in place (empty, one per session that had a refresh).
- **Test.** An integration test (`slow` class, R32 M5) runs 16 processes that each register 200 objects concurrently. It asserts no lost writes and no `SQLITE_BUSY` surfaced as an error outside hook mode.

---

## 6. `ObjectType` trait and contract tests (D-20)

### 6.1 The trait

```rust
// crates/core/src/types/mod.rs  (signatures are the design; bodies are P02/P05 work)
pub trait ObjectType: Send + Sync {
    /// Stable type key stored in `objects.type`: "file", "worktree", "branch", ...
    fn key(&self) -> &'static str;

    /// list/locate, part 1: raw user or hook input -> canonical exact locator (FR-OBJ-2).
    /// Pure apart from local, non-network reads (realpath, git rev-parse).
    fn canonicalize(&self, raw: &RawLocator, ports: &Ports) -> Result<Locator, TypeError>;

    /// list/locate, part 2: does the thing exist now? Exists | Gone | Unknown(reason).
    fn locate(&self, loc: &Locator, ports: &Ports) -> Result<Existence, TypeError>;

    /// list/locate, part 3: unregistered candidates near registered objects (FR-STAT-3).
    /// Default: none.
    fn discover(&self, near: &[Locator], ports: &Ports) -> Result<Vec<Locator>, TypeError> { Ok(vec![]) }

    /// check (state): the type-specific clean gate (FR-DEL-4). Pass, or Refuse(reasons).
    fn check(&self, obj: &ObjectView, ports: &Ports) -> Result<TypeCheck, TypeError>;

    /// check (blockers): checked-blocker conditions this type evaluates (FR-OBJ-7).
    fn conditions(&self) -> &'static [ConditionKind] { &[] }
    fn evaluate(&self, cond: &Condition, ports: &Ports) -> Tri; // True | False | Unknown — never Err

    /// sanity-pass contribution + clean: the exact effects a clean would perform,
    /// and the filesystem roots those effects may touch (FR-DEL-1).
    fn plan_clean(&self, obj: &ObjectView, mode: DeleteMode, ports: &Ports) -> Result<CleanPlan, TypeError>;

    /// clean: execute an approved plan. Must perform only the plan's effects.
    fn execute(&self, plan: &ApprovedPlan, ports: &Ports) -> Result<CleanOutcome, TypeError>;
}
```

P02 declares only `key`, `canonicalize`, `locate`, and `conditions`, and returns `BrotError` in place of `TypeError`. The remaining methods arrive with the milestones that call them (P03, P05), because `todo!()` bodies fail the lint gate.

The verbs map to D-20's list as follows:
- "list/locate" is `canonicalize`, `locate`, and `discover`;
- "check" is `check`, `conditions`, and `evaluate`;
- "sanity-pass contributions" is `CleanPlan.roots` and `CleanPlan.effects`;
- "delete/clean" is `plan_clean` plus `execute`.

`Ports` bundles the port trait objects from §1.2. Network-capable ports are reachable only from `evaluate`, `check`, `plan_clean`, and `execute`.

**Registration bus (the T7 §10 shape).** The composition root calls `register_builtin_types(&mut TypeRegistry)`. Every built-in type goes through it, and nothing else knows the concrete types. A future external loading method only has to feed the same `TypeRegistry`. Which method, among `brot-<type>` binaries on `PATH`, compiled-in Cargo features, or WASM components, is **deferred** (OOS-5; Q-EXT records "seam decided (D-20); loading method deferred").

### 6.2 Built-in types

| Type | `check` (FR-DEL-4) | `evaluate` conditions | `plan_clean` effects |
|---|---|---|---|
| `file`, `directory` | Sanity pass only | `path-absent` | `Quarantine` / `Trash` / `Unlink` of the path set, per mode (FR-DEL-10–13) |
| `worktree` | `git status --porcelain=v2 --untracked-files=all --ignore-submodules=none` is empty (no uncommitted or untracked changes). The explicit flags override a user's `status.showUntrackedFiles=no`, which would otherwise hide untracked files. Every commit on the worktree's HEAD is reachable from some remote-tracking ref (`git rev-list HEAD --not --remotes` is empty) | `path-absent` | `GitWorktreeRemove` (`git worktree remove <path>`). `--force` is added only when the stage-7 override gate cleared a stage-4 refusal for this object. No `git worktree prune`: it acts on every worktree in the repository, and `remove` already deletes the target's administrative entry (FR-DEL-6). |
| `branch` (local) | Merged into its base (`git merge-base --is-ancestor`), or its head commit exists on a remote (`git branch -r --contains <sha>`) | `branch-merged` | `GitUpdateRef refs/brot/backup/<obj-id> <sha>`, then `git branch -d` |
| `branch` (remote) | Head fetched and recorded; lease target equals the recorded SHA | `branch-merged` | `GitFetch`, `GitUpdateRef refs/brot/backup/<obj-id> <sha>`, `GitPushDeleteLeased` (FR-DEL-7 command verbatim) |
| `pr` | None (closing is reversible) | `pr-merged-or-closed` | Open: `GhPrClose`. Merged or closed: `MarkOnly` |
| `cloud` | None | `cloud-gone` (runs the check command, if one is registered) | `PrintCommand` only (FR-CLOUD-3) |
| `custom` | None; always needs a human or `--force-agent` unless a check command exists | — | `MarkOnly` (a recorded clean) |
| any | — | `object-cleaned` (evaluated by core from the store, not by a type) | — |

As built (P03 review, D1): absence is proven only inside an existing directory. `locate` for `file`, `directory`, and `worktree` returns unknown ("the containing directory <dir> is missing") when the path's parent directory does not exist, and `path-absent` evaluates `unknown` with the same reason; a real `gone` or `true` needs an existing parent without the entry.

The local-branch backup ref is a design addition: it costs one `update-ref` and makes a local branch restorable the same way FR-DEL-7 makes a remote one. File and directory modes (quarantine, trash, hard) apply only to `file` and `directory`, as D-4 scopes them. A worktree is recoverable because its check demands a clean tree and remote-reachable commits. Ignored files are the exception: `git worktree remove` deletes them without refusing, so `plan_clean` lists them (`git status --porcelain=v2 --ignored`) in the printed plan, and the deny list and sanity pass see them. T4 conflict C-4 asks for more (§15).

### 6.3 Contract test suite

`pub fn assert_object_type_contract<T: ObjectType>(label: &str, make: impl Fn() -> T, fixtures: &TypeFixtures)` lives in core and is called once per built-in type from `crates/core/tests/object_types.rs`. It runs against recording fakes (`FakeFs`, `FakeGit`, `FakeForge`, `FakeCommand`). Each fake logs every call and panics on any call not in the test's allow-list.

| # | Property every implementation must hold |
|---|---|
| C1 | `canonicalize` is deterministic and idempotent: `canonicalize(canonicalize(x)) == canonicalize(x)`. Property-tested (`proptest`) over generated paths and URLs. |
| C2 | `canonicalize` and `locate` make no network call (the fake forge and `git fetch`/`push` panic). This supports FR-HOOK-7. |
| C3 | `evaluate` never returns `Err`. A port failure becomes `Unknown`, and `Unknown` never satisfies a blocker. |
| C4 | Every path an `execute` touches is inside `plan.roots`, and every effect executed is in `plan.effects`, in order. The recording fakes check this. |
| C5 | `plan_clean` is pure with respect to mutation: running it twice yields equal plans and records no mutating fake call. `--dry-run` prints exactly that plan (FR-DEL-5). |
| C6 | `check` returning `Refuse` stops `object clean` unless an override is present, and the deny list stops it even then. This is asserted through the core clean service with each type plugged in. |
| C7 | After a successful `execute`, `locate` returns `Gone` (or `Unknown` for `cloud` and `custom`). |
| C8 | A type that declares a condition in `conditions()` evaluates it, and never evaluates one it did not declare. |

Real-adapter coverage: the same suite runs a second time for `file`, `directory`, `worktree`, and local `branch` against `SystemFs` and `GitCli` in temporary directories (`slow` class). Remote-branch and PR cases run against a local bare repository and a stub `gh` on `PATH` (`live` class only for real GitHub).

---

## 7. Related-object scope (D-21)

**Rule.** A session's default related objects are:
- the objects with an action-log entry from the session itself;
- the same for every session reachable by following `continues` edges (to earlier sessions) and `spawned` edges (to subagents), recursively and in any mix;
- `forked_from` edges are never followed.

```sql
WITH RECURSIVE scope(sid) AS (
  SELECT :session_id
  UNION                                   -- UNION, not UNION ALL: terminates on cycles
  SELECT l.dst FROM session_links AS l JOIN scope AS s ON l.src = s.sid
  WHERE l.kind IN ('continues', 'spawned')
)
SELECT DISTINCT a.object_id
FROM action_log AS a
WHERE a.session_id IN (SELECT sid FROM scope) AND a.object_id IS NOT NULL;
```

As built (P03): the object selection also requires `a.action NOT IN ('blocker-evaluate', 'doctor', 'doctor-fix', 'check-run', 'import', 'prune')` (`NON_SCOPING_ACTIONS` in core). Those entries record checks and maintenance, not intent, so `blocker evaluate --all` or `doctor` run from a session does not pull every object it touched into that session's scope. Every other action kind counts, `adopt` included. The inferred-link marker ignores the same kinds. As built (P03 review, D4): so do the object counts and lists of `session list` and `session view`.

SQLite documents that "a recursive common table expression can be used to write a query that walks a tree or graph" (sqlite.org/lang_with.html). Edge direction follows §3.2: for both followed kinds, `src → dst` points from the scoping session toward the sessions whose objects it inherits.

**Fork hint.** When the calling session has a `forked_from` edge, `brot` runs the same query from the parent. It prints one line for objects in the parent's scope that are not in the fork's own scope:

```
3 objects in parent session ses_41 (claude-code 7f3e…); use --session ses_41
```

The hint is also a `hints[]` entry in `--json` output.

**Worked example.**
1. Session A registers `obj_1`.
2. `/clear` creates B, linked `B continues A`.
3. B spawns subagent S, linked `B spawned S`, and S registers `obj_2`.
4. B is forked into F, linked `F forked_from B`, and F registers `obj_3`.

Default scopes: A sees {1}. B sees {1, 2}. S sees {2}. F sees {3}, plus the hint "2 objects in parent session B".

**Missing links never guess.** Links come only from:
- an explicit payload field (`link_source=hook`);
- an FR-HOOK-3 reading of the harness's own session files (`inferred`);
- the same-process rule in §10.3 (`inferred`);
- `brot session link` from a human TTY (`human`).

No cwd or time correlation is used. When no link exists, the walk returns only the session itself, which is exactly D-7. Output marks objects that are in scope only through an `inferred` link: `(via inferred link: codex.session_meta.forked_from_id)`.

**Users of the scope.**
- `object list` and `blocker list --mine` (FR-STAT-1, FR-OBJ-7d) use it by default.
- The session-start FYI (FR-STAT-7) uses it.
- `doctor` without flags (FR-STAT-10) uses it.
- The session cleanup state (FR-SES-5) is `clean`, `outstanding`, or `blocked`, computed over the same set.
- `--all` and `--session <id>` keep their meaning. `--session <id>` applies the same D-21 walk from `<id>`.
- With no calling session, the default is all objects (FR-OBJ-13a).

As built (P03):
- The walk is two store reads, `related_sessions` and `related_objects`; results are ordered by ID.
- The fork hint counts the parent's outstanding objects (not `cleaned` or `gone`), whatever `--status` filter the listing used.
- `object list` and `blocker list` print one hint per `forked_from` parent. As built (P03 review, D3): the parents are collected from every session in the walk, not only the scoping one, so a fork that was continued (`/clear`, resume) keeps its hint; a parent is hinted once, and a parent inside the walk is not hinted. Under `-o json`, the document gains a `hints` array (`kind`, `message`, `session`, `objects`) only when there is a hint. `jsonl` and `name` carry no hint.
- The inferred-link marker appears on `object list` rows only, as `via_inferred_link` in JSON, omitted when unset.
- An object is marked when every session that brings it into scope is reached only through an `inferred` link. The rule shown is that of the first inferred link on the path to the lowest such session ID.
- FR-SES-5: `blocked` when any related object is `blocked`; else `outstanding` when any related object has a status other than `cleaned` or `gone` (so `keep` counts); else `clean`.

---

## 8. Status, blockers, and `doctor` (FR-STAT)

### 8.1 Reads never evaluate

`object list` (the old `status`) and `object list --status blocked` (the old `blocked`) read stored rows only (FR-STAT-5). Every row shows its freshness: `blocked · as of 09:14`.

### 8.2 Evaluation triggers (FR-STAT-5, 6)

The configuration key is `evaluate.triggers`, an array that defaults to `["on-demand", "session-start"]`. Recognized values are `on-demand`, `session-start`, and the reserved `scheduled`. `scheduled` parses and is rejected with "not available in v1", so OOS-6 fits the same configuration.

`brot blocker evaluate` evaluates every open `checked` blocker in scope through the owning type's `evaluate`. It writes `last_result`, `last_evaluated_at`, and the state change, plus a `blocker-evaluate` action when the state changes (FR-STAT-8).

As built (P03): the scope is `blocker list`'s (`--mine`, the default, or `--all`), so blockers on `cleaned`, `gone`, and also `cleaning` objects are skipped. Each condition goes to the type that declares it (`path-absent` to `file`, `branch-merged` to `branch`, `pr-merged-or-closed` to `pr`, `cloud-gone` to `cloud`; `object-cleaned` is read from the store and is true only for a `cleaned` target). Evaluation runs outside any transaction, network checks (`pr-merged-or-closed`) first and local checks last; each result is stored with the time taken just before its own check ran (review E2), and one write then records them all. The caller's session is read, never revived or created (review E4). Each `gh` call is bounded at 30 s, including its output pipes, which are not waited on past 200 ms after `gh` exits; a SIGINT or SIGTERM kills a running `gh`, stops before the next blocker, writes nothing, and exits 130 or 143 (review E3). Open and `satisfied` checked blockers are evaluated; `resolved` ones never are. `true` satisfies an open blocker, `false` reopens a satisfied one (a reopened PR, a re-created path, new unmerged commits), and either change appends a `blocker-evaluate` action and recomputes the object's status in the same write; `unknown` keeps the state, so it never satisfies and never reopens. `blocker resolve` accepts an open or a `satisfied` blocker (FR-OBJ-7b); once `resolved` it is never evaluated again, and resolving it again changes nothing. `unknown` carries its reason in the output, never in `last_result`; after an `unknown` check, `blocker list` and `object view` show `<state> · last check unknown at HH:MMZ` rather than an "as of" time (review E6). A missing or unauthenticated `gh` is `unknown` with exit 0, not `BROT401` (contract C3). The network-capable `ForgePort` is passed to the evaluating service call, not held in `Services`, and `ObjectType::evaluate` receives `EvalPorts` (local ports plus the forge), so `canonicalize` and `locate` cannot reach it (C2). `branch-merged` (as fixed after review E1) compares R, the branch tip recorded when the blocker was added, C, the current tip, and B, the base tip. A missing ref or any git failure is `unknown`. C must be an ancestor of B, or the result is `false`. If R was not in the base when the blocker was added, the recorded work must be in the base: R is an ancestor of B, or every commit of `B..R` has a patch-equivalent in B (`git cherry B R` lists at least one commit and no `+` line, so rebase-then-merge counts); because `git cherry` skips merge commits, a `B..R` that contains a merge commit (`git rev-list --merges B..R`) is never proved this way (review N1); otherwise `false` with "the commits recorded when the blocker was added (<sha>) are not in <base>". If R was already in the base (a fresh branch, marked `(already merged)`), the branch's own commits must have arrived through a merge commit. C equal to R, or an ancestor of R (a branch moved backwards), is `false` with "<ref>: no commits of its own were merged into <base>". C equal to B, or on B's first-parent chain since R (`git rev-list --first-parent R..B`), is `unknown` with "<ref> now points into <base>'s own history; whether its commits were merged cannot be told" (review N2): a branch synced or pulled to its base looks like work fast-forwarded into it, and `unknown` keeps an open blocker open and a satisfied one satisfied. Any other C is `true`. Moving the branch ref (`git branch -f`, a pull or a rebase of the branch) therefore never satisfies a blocker. Known limits: a fresh branch moved onto another branch's commits that a merge commit brought into the base after R cannot be told from its own work, and evaluates `true`. The most ordinary form needs only `git pull` on both branches: an empty branch is fast-forwarded to the upstream tip, and the base, a local branch with a commit of its own, then pulls the same upstream with a merge commit. A blocker on a branch that has no commits yet is therefore weak evidence until the branch has work of its own; the add-time hint says so; work fast-forwarded into the base from a branch that was empty when the blocker was added is never `true`, only `unknown` (the add-time hint says so: resolve it by hand, or use a `pr-merged-or-closed` blocker); a squash merge, a rebase-merge whose local branch was not updated, and work amended or squashed locally after the blocker was added and then merged evaluate `false` (review N3: the current tip is never accepted in place of the recorded commits, since a reset onto another merged branch would then satisfy the blocker; the reason says to resolve the blocker by hand with `brot blocker resolve <id>` or to use a `pr-merged-or-closed` blocker); a branch deleted after merging is `unknown`; a recorded commit that no longer exists (rewritten, then garbage-collected) is `unknown` with the same resolve-by-hand advice, never `true` (review N4). A reference without a recorded tip (written by an early P03 build) keeps the plain ancestry rule.

### 8.3 `doctor` (FR-STAT-3, 9, 10; FR-HOOK-5a, 9; NFR-STO-3)

1. **Compute in memory.** For each object in scope: re-evaluate blockers, check session liveness (§10.4), run `locate`, and call `derive_status`.
2. **Report.** For each object: stored status, computed status, what changed and why, and whether a fix is recommended.
3. **Write only with `--fix`.** A report-only run appends exactly one `doctor` action and writes nothing else (FR-STAT-9). It never migrates: a schema-behind database is reported, and `--fix` migrates (§4). As built (P06): so it runs no cloud check command, since each run is logged; `--fix` does (§11).
4. **Sections beyond objects:**
   - attribution per harness, which checks whether recent agent-shell registrations arrived `unattributed` (FR-HOOK-5a, T4 DG-06);
   - hooks per harness: installed, trusted or approved, and last event seen, from `hook_events` and harness config (FR-HOOK-9; how trust is read per harness is in §10.5);
   - objects stuck in `cleaning`. `--fix` recovers them from the claim records, never by guessing:
     - no `pending` quarantine row (hard, trash, git, and PR effects): run `locate`; if the object is gone, write `cleaned`, otherwise write its derived status;
     - a `pending` row with the original present and the destination absent: the move never happened; mark the row `abandoned` and write the derived status;
     - original absent and destination present: the move completed; verify the destination (SHA-256 for `copy-verify-delete`), then mark the row `held` and the object `quarantined`;
     - both present (an interrupted copy or delete): report both paths and change nothing; a human decides;
   - `--discover` candidates (FR-STAT-3);
   - the database on a network filesystem (§3.1).
5. **Network warning.** `--all` prints "evaluating N checked blockers; this makes network calls" before running (FR-STAT-10).

As built (P03):
- **Status rules.** `compute_status` in `service/doctor.rs` wraps `derive_status`. Only `active`, `blocked`, and `ready` objects become `gone` when `locate` says gone. `keep`, `quarantined`, `cleaning`, and `cleaned` never do; a missing `keep` object stays `keep` with a note. A `locate` result of unknown (or a `locate` error, an unknown type, a malformed locator) never changes a status. A `cleaned` or `gone` object found present again gets a note; registering it again revives it. The computed status is never `ready`, because type checks arrive with clean (P05). A missing containing directory or repository is unknown (§6.2, D1); the report notes "location missing; if you removed it, run `brot object mark-cleaned <id>`" and changes nothing.
- **The caller.** In both modes the caller's session is resolved read-only: `doctor` actions name it only when it is already stored, a first-seen harness session is not created, and a `presumed-dead` one is not revived (an exception to §10.4, because `--session` is a scope flag here and `--fix` writes only what its report showed). An unknown `ses_<n>` is `BROT301`. Worktrees git still lists but whose directory is gone are not discover candidates.
- **The open.** A report-only run opens the database with `SqliteStore::open_unmigrated`: no directory is created and the database file is never created, the journal mode is not converted, `migrate.lock` is not taken, and nothing migrates. A missing file or a schema behind is reported and the run writes nothing at all, not even the `doctor` action, and checks no objects: rows in an older schema are not read with newer code. `--fix` takes the normal open, which migrates or creates, and reports `schema migrated (vN → vM)`. As built (P03 review): the open is read-write, since the run appends its `doctor` action, so SQLite may create `<db>-wal` and `<db>-shm` while it runs. When neither existed beforehand they are gone after it closes. When either existed (another process has the database open, or left them behind) the WAL is made persistent, so the run removes neither, and a missing one may be created and left. A schema that is behind or too new is closed without a checkpoint (`SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE`), so `brot.db` stays byte-identical even when another process left frames in the WAL; a current schema is closed normally, since that run writes its `doctor` entry anyway. A dangling symlink at the database path reads as a missing database. A read-only connection is not used: on a WAL database it creates the side files and cannot remove them.
- **`--fix`.** One transaction writes the liveness of every judged session and the `orphaned` flag (machine-wide, as `session list` does, so that no orphan is missed), then the evaluation results with a `blocker-evaluate` action per state change, as `blocker evaluate` does, then each status, after re-checking it against the stored row. It appends one `doctor-fix` action per changed object and one `doctor` action for the run. Blockers are evaluated once; the report and the write use the same results. Evaluation goes through the same `evaluate_timed`/`record_timed` as `blocker evaluate`: network checks first, and each `last_evaluated_at` is the time that blocker's own check ran. A signal noticed during evaluation stops `doctor` before any report or write; it fails with `BROT901` (exit 130, or 143 for SIGTERM).
- **Scope.** `--object` checks one object whatever the session scope and conflicts with `--all`; `--type` is repeatable and filters the scope. Every status is checked, so finished objects are covered. The network warning goes to stderr (dropped by `-q`) when the scope is the whole machine (`--all`, or no calling session, FR-OBJ-13a), evaluation is enabled, and N > 0.
- **Triggers.** Without `on-demand` in `evaluate.triggers`, `doctor` does not evaluate and says so; stored blocker states are used, and the rest of the report runs. `blocker evaluate` refuses with `BROT203`.
- **`--discover`.** Repositories are the `repo` fields of the worktree and branch objects in scope. Candidates are linked worktrees (not the primary checkout) and local branches, except the branch the primary checkout has out and the local twin of `refs/remotes/origin/HEAD`, minus anything registered in any status. Each carries the `brot object register` command (a branch as `--repo <common-dir> -- <full ref>`, so a name that looks like a ref or an option registers as itself); nothing is registered. An item that cannot be canonicalized is reported in `discover.errors` and the rest are still listed; branches are listed with one `git for-each-ref` and no git call per branch (P03 review, D2).
- **Network filesystem.** The type comes from the mount table (`/proc/self/mounts`, else `/sbin/mount`); a type that cannot be read gives no warning.
- **Legacy blockers (P03 review, D5).** An open or satisfied `branch-merged` blocker on an evaluable object whose stored reference `is_legacy_branch_merged` (the evaluation code's detector, `legacy_branch_blockers`) was written by v0.2.1 from the raw `--ref` text and evaluates `unknown` forever. The report lists each one (`legacy_blockers`, absent when empty) with the advice to resolve it and add it again with `--base`.
- **Not yet.** Objects stuck in `cleaning` are listed, and `--fix` leaves them, saying that recovery arrives with clean (P05).

As built (P04-T05), the per-harness sections:
- **Hooks** (`hooks`, FR-HOOK-9): for Claude Code, Codex, Muse and OpenCode, in that order: the declaration and consent read from harness config (§10.5); the newest `hook_events` row however old (time, event, outcome); the events and `error` events of the last 24 h (the §10.5 firing window, `FIRING_WINDOW`); and the plugin version of the newest event that carries one (a later event without a version does not hide it). Each entry carries what the user can do (FR-HOOK-17: install the plugin, enable, trust or approve it, check `hook.log`), pointing at `docs/hook-contract.md`.
- **Attribution** (`attribution`, FR-HOOK-5a): over the last 7 days (`ATTRIBUTION_WINDOW`; explicit registrations are rarer than hook events): the number of `unattributed` registrations, machine-wide, and per harness the hook events and the explicit `agent` or `agent-requested` registrations that resolved to one of its sessions. An `unattributed` registration names no session, so it is never assigned to a harness, and `hook` registrations prove nothing about the agent shell. Nor does a registration whose command line named its session with `--session` (its `origin` argv holds `--session` or `--session=`), so it is not counted; a session from `BROT_SESSION` or a harness variable is, since both reach brot through the environment and cannot be told apart. The verdict: `working` (at least one resolved); `suspect` (hook events, none resolved, unattributed registrations exist, and this is the only harness with hook events in the window, the only evidence that points an unattributed registration at a harness, P04 review G5); `unclear` (the same, but other harnesses sent hook events too); `no-data` (hook events, no explicit registration at all); `no-hook-events`. When any registration arrived unattributed, the section lists the possible causes once, machine-wide and neutrally (`unattributed_causes`: a harness variable or the OpenCode prefix not reaching the shell, or brot run with no terminal outside any agent). A `suspect` verdict says which variable may not reach the shell (`CLAUDE_CODE_SESSION_ID`, `CODEX_THREAD_ID` and Codex's `shell_environment_policy`, `MUSE_SESSION_ID`, or `OPENCODE_SESSION_ID` and the `BROT_SESSION=opencode:<id> ` prefix, §10.2).
- **Shape.** Both are machine-wide whatever the scope; with `--object`, `--type`, `--session` or `--all` each carries `scope_note` (`BROT_SESSION` reaches the same option, so it also adds the note). They are absent when the database was not checked (schema behind or missing), so no older-schema row is read. They never count in `changes`, a report-only run still writes only its `doctor` action, and `--fix` changes nothing for them. Two narrow store reads serve them (`hook_event_stats`, `registration_stats`); no network call and no migration. In the table they print before the closing changes line; `jsonl` adds one `hooks` and one `attribution` line per harness; `name` is unchanged (it lists objects with a fix, and nothing here is brot's to fix).
- **Not reported:** the per-harness `harness_pid` capture of §10.4 (V8).

---

## 9. Safe deletion pipeline (FR-DEL)

`brot object clean <id>… [--mode M] [--dry-run] [--force | --force-agent --reason R] [--yes]` runs these stages for each object. Per R6.3, it continues past a failed object and exits 1 if any failed:

| # | Stage | Fails with |
|---|---|---|
| 1 | **Resolve.** The ID must be a registered object (FR-DEL-6) that is not already `cleaning`. | `BROT301`, exit 3; already `cleaning`: `BROT508`, exit 5 |
| 2 | **Fresh status (FR-OBJ-4c).** Re-evaluate the object's blockers (network allowed), call `locate`, and recompute `needs_validation`, then `derive_status`. If the result differs from the stored status, write the correction and refuse. Under `--dry-run` the correction is reported, not written. | `BROT502`, exit 5 |
| 3 | **Cleanable?** No unresolved blocker (FR-OBJ-7c), not `needs_validation` (FR-OBJ-5b), not `keep`. | `BROT503`, exit 5 |
| 4 | **Type check.** `ObjectType::check` (FR-DEL-4). | `BROT504`, exit 5 (overridable) |
| 5 | **Plan.** `plan_clean` produces `effects` and `roots`. | — |
| 6 | **Sanity pass**, detailed in the list below. | Deny list: `BROT505`, exit 5 (not overridable). Sanity: `BROT506`, exit 5 (overridable). |
| 7 | **Override gate (FR-DEL-9).** `--force` only from a human at a TTY. `--force-agent` requires `--reason`. Both clear stages 4 and 6b only, never 6c. An override is recorded in the plan here and persisted in stage 10a as an `override` action with the session, trust, and reason; `object list` then shows a `! overridden` marker. An override that cleared stage 4 also selects the effect variant that needs it (for a worktree, `git worktree remove --force`); the deny list (6c) is never affected. | `BROT201`, exit 2 for a bad flag combination |
| 8 | **Confirm (R8.1).** Whenever stdin is a TTY: a stderr prompt listing the plan, skipped by `--yes`. `--no-input` without `--yes` fails. With no TTY there is no prompt, which is the agent case in FR-DEL-8 and D-3. If a harness ever gives an agent shell a TTY (V9), the T4 skill passes `--yes`, which supplies consent and overrides nothing. | `BROT205`, exit 2 |
| 9 | **Dry run** stops here and prints the plan with no side effects (FR-DEL-5, R8.6). Every earlier stage is read-only under `--dry-run`: stage 2 reports without correcting, and stage 7 persists nothing. Blocker check commands still run, as they do for `blocker eval`. | — |
| 10 | **Claim, then execute.** (a) **Claim**, in one `BEGIN IMMEDIATE` transaction: re-read the stage-3 facts (stored status, unresolved blockers, `needs_validation`, `keep`) and refuse if any changed since stage 3. Otherwise write `cleaning`, any `override` action, and, for quarantine, a `quarantine_items` row in state `pending` holding both paths and the method. (b) Re-`lstat` every path, refusing if anything changed since stage 6; a refusal returns the object to its derived status and marks the row `abandoned`. (c) `execute`. (d) In one transaction: the final status, the row to `held` with `moved_at`, and the `clean` action. | Claim: `BROT508`, exit 5. Effect: `BROT101`, exit 1 |

**The `cleaning` claim.** `BEGIN IMMEDIATE` serializes writers but does not revalidate what an earlier transaction read, so stage 10a re-reads the facts that stage 3 approved. From the claim until stage 10d, any write that could make the object uncleanable or change its plan refuses with `BROT508`: `blocker add`, `object validate`, `object update`, and a second `object clean`. A crash leaves the claim in place for `doctor --fix` (§8.3).

Stage 6, the sanity pass (FR-DEL-1–3a), works over the whole effect set:
1. **Expand the path set.** Expand every root to its full path set by walking without following symlinks (`lstat`). This is the "full resolved set" that `--dry-run` prints.
2. **Check symlinks.** For every symlink in the set, resolve its target. A target outside the root's tree is flagged. A recursive delete containing a flagged link refuses.
3. **Apply the deny list** to the root's `realpath` and to every path in the set:
   - exact entries: `/`, `$HOME`;
   - every primary repo root, meaning any directory in the set whose `.git` is a directory;
   - prefix entries;
   - `brot`'s data dir, except that `restore` and `purge` may touch `quarantine/` entries recorded as `held`.

   No flag or environment variable overrides the deny list (FR-DEL-3, D-15). FR-DEL-3 says that to delete a protected path, "a human first edits the deny list in config". So the effective list is the built-in default list, plus every `deny.paths`/`deny.prefixes` entry from every layer, minus the exact entries named in `deny.unprotect` in the **user or system** config file. A project config can only add (§13).

   `deny.unprotect` takes exact paths only, never a prefix or a pattern. That makes unprotecting a cloned repo root a deliberate, one-path edit, for example `unprotect = ["/Users/s/c/old-clone"]` to clean an agent's clone. `brot` never writes config, so an agent can make that edit only by writing the file outside `brot`, which D-5 already accepts as possible.

**Modes (FR-DEL-10–14).** For `file` and `directory`, the mode is resolved in this order: `--mode` flag, then the per-type config key, then the global config key, then the default `quarantine`.

- **`quarantine`**
  - Target: `<data>/brot/quarantine/<obj-id>/<n>/<basename>`.
  - Same volume (compared by `st_dev`): one `rename(2)`.
  - Different volume: copy, verify (size + SHA-256 of every file), then delete (FR-DEL-14).
  - Retention defaults to 14 days. `brot quarantine purge` removes `held` items older than the retention window; nothing expires on its own.
  - `brot object restore <id>` refuses if the original path is occupied (`BROT507`, FR-DEL-11), then reverses the recorded method. A `rename` item is renamed back. A `copy-verify-delete` item lives on another volume, where `rename(2)` fails with `EXDEV`, so restore copies it to a temporary sibling of the original path, verifies size + SHA-256, re-checks that the original path is still free, renames the sibling into place, and only then deletes the quarantine copy.
- **`trash`:** the `trash` crate (5.3.0; the README says "The library supports Windows, macOS, …"), compiled only for `target_os = "macos"`. Choosing it on Linux is `BROT203`, exit 2 (FR-DEL-12).
- **`hard`:** `unlink` or recursive remove of the sanity-passed set (FR-DEL-13).

---

## 10. Hook integration

### 10.1 Entry point and event model (FR-HOOK-1)

`brot hook <harness> <event>` reads at most 1 MiB of JSON from stdin. It normalizes the payload into one `HookEvent` enum, handles it, and writes harness-correct JSON (or nothing) to stdout.

As built (P04-T01), in `core::hook`:
- **`HookEvent`** = `{harness, session, subagent, cwd, transcript, kind}`. `session` is the parent session's harness ID and `subagent` the child's, when the event came from inside a subagent and the harness names the parent. The adapters normalize this, because Claude Code and Muse put the parent in opposite places (§10.3). When the harness does not name the parent (OpenCode tool events inside a child, Muse without `MUSE_SESSION_ID`), `session` is the event's own session and `subagent` is empty; the session links tell the two apart later.
- **`EventKind`**: `SessionStart{source}` (the `StartSource` values; an unrecognized one is `unknown`), `SessionEnd{reason}`, `ToolUsed{tool}`, `SubagentStart{child, agent_type}`, `SubagentStop{child}`, `Compacted`, `ExecutionEnded{reason}` (OpenCode).
- **`ToolUse`**: `Shell{command, cwd, failed, output}` or `FileWrite{path, change}`. `failed` is true for a failure event, a non-zero exit, or an exit status the payload does not give. `path` is `Absolute` or `Relative` (base unknown; never joined to the hook process's cwd). `change` is `Created`, `Modified`, or `Unknown`. A failed write produces no `FileWrite`.
- **Ignored** results carry a reason instead of an event: `unknown-event` (any name the adapter does not handle; the payload is not read), `untracked-tool`, `failed-file-write`, `reminder-observer` (Muse), `no-parent-session` (Muse).
- Each adapter (`core::hook::{claude_code, codex, muse, opencode}`) is a pure `parse(event, payload bytes, HookEnv) -> Result<Parsed, BrotError>`. `HookEnv` holds only `MUSE_SESSION_ID`. `core::hook::output::render(harness, event, &HookOutput) -> Option<String>` gives the exact stdout. Adapters are fixture-tested from every file in `tests/fixtures/hooks/` (P04-TS02, FR-HOOK-10).
- **Dispatcher.** `HookDispatcher` has three phases, so no process I/O happens inside a transaction (§5): `gather` (ports, no store), `apply` (inside the one `BEGIN IMMEDIATE` transaction that also writes the `hook_events` row; returns the event's session and its `HookOutput`), and `after_commit` (never fails). If `apply` fails, the transaction rolls back and the event is recorded as `error` in a second transaction. P04-T01 ships `RecordOnly`, which links the row to a session only when one already exists and creates nothing. Later lanes implement session handling, registrations, and the session-start context through the same trait.
- **Output.** Only session-start events have an output slot (`HookOutput::SessionContext`, filled in P04-T04). Every other event prints nothing, because Claude Code reads plain `SessionStart` stdout as context.

As built (P04-T04), the session-start context (FR-STAT-7, FR-OBJ-5c), in `core::service::fyi`:
- **Content.** Only the starting session's D-21 related objects (§7), rendered after the event's links are written, so a `/clear` continuation sees its inherited scope. Objects that are `cleaned` or `gone` are left out, as in `blocker list`. Two lists, nothing else:
  - blockers that cleared since the session last saw them: a blocker now `satisfied` (cleared at the time of the `blocker-evaluate` action that satisfied it) or `resolved` (at `resolved_at`), later than "since". A blocker resolved by a session inside the scope is left out, because that session has seen it. A blocker that cleared and was reopened is open, so it is not listed;
  - the still-open `agent` blockers, at every start.
- **Since.** The session's own `last_fyi_at`; for a session that has none yet, the latest `last_fyi_at` among its related sessions (so `B continues A` starts where A last looked); otherwise no lower bound.
- **Render failure.** A read that fails while rendering skips the context and the stamp; the session-start writes still commit (§10.3, D1).
- **Write.** `last_fyi_at` is set in the transaction that produced the text, also when the text is empty, to the event time, or to the newest listed clear when that is later (a clear written between the hook's start and its transaction), so nothing listed is listed again.
- **Empty.** No item: nothing is printed at all.
- **Text.** Plain lines, ordered by blocker ID:
  ```
  brot: blockers on this session's related objects (details: brot blocker list --mine)
  Cleared since this session last saw them (1):
  - blk_1 path-absent /w/lockfile · satisfied 2026-11-12 09:00Z · on obj_1 file /w/report.txt (auto-detected; verify before cleanup)
  Still-open agent blockers (1):
  - blk_2 "wait for design review" · open · on obj_1 file /w/report.txt (auto-detected; verify before cleanup)
  ```
  Each item reads: the blocker ID, its condition and reference or its quoted text, its state (with the clear time for a cleared one), then the object ID, type and locator, then the FR-OBJ-5c label when the object has `needs_validation`. As built (P04 review C1): a line over 200 characters shortens the locator in the middle first, keeping its start and end (down to 24 characters), then the blocker's text or reference at its end; the IDs, the state, the type and the label are always kept. Validation work is not listed on its own: FR-STAT-7 names only the two lists.
- **Bound.** At most 10 items per list, then `- … and N more; run 'brot blocker list --mine'` (the Codex row of §10.3). Each line is at most 200 characters. Control characters, the line and paragraph separators U+2028 and U+2029, and the bidirectional controls (U+061C, U+200E, U+200F, U+202A–U+202E, U+2066–U+2069) become spaces. The text is at most 25 lines, 5,025 characters (`fyi::MAX_CHARS`) and 4,096 bytes (`fyi::MAX_BYTES`, inside Codex's ~2,500-token cap even for text that tokenizes badly): when the bytes would exceed it, fewer items are shown per list and the rest are counted (as built, P04 review X3). The text holds IDs, types, locators, conditions, references and agent blocker text, all stored rows; it never holds file contents.
- **Known limit.** A blocker evaluation takes its write time before its transaction begins. A session start that commits inside that window stamps a later `last_fyi_at`, and that clear is not reported to that session.

**Fail-open (FR-HOOK-8).** Every path through `brot hook` exits 0, including:
- a parse error;
- an unknown event;
- a locked database;
- a schema-behind database;
- a panic, which is caught by `catch_unwind` at the hook boundary.

Failures are appended to `$XDG_STATE_HOME/brot/hook.log` and recorded in `hook_events` with `outcome=error` when the database is reachable. Unknown event names, including a future `pre-tool` from T4's HC-07a, are `outcome=ignored` and produce no output. `brot` therefore never breaks a hook declaration it does not yet handle (see §15, C-1).

As built (P04-T01):
- `main` routes to the hook boundary when `hook` is the first argument (and no `-h`/`--help` follows), before argument parsing, context resolution, or configuration, so none of them can fail a hook. `brot help hook` documents the contract; the subcommand is hidden from the top-level list.
- The panic hook is replaced and the panic is caught, logged, and written to `crash.jsonl`. Signals keep their default disposition. stdin is not read from a terminal; at most 1 MiB + 1 bytes are kept, and the rest of an oversized payload is drained.
- The database is opened with the report-only `open_unmigrated` (§4) and the 250 ms busy wait (§5). A missing database is not created, and a schema behind is not migrated: the event is parsed, logged, and not recorded. A lock held past the wait loses the event to the log, with no retry.
- An unknown harness (or `other`) is logged and not recorded, since `hook_events.harness` holds only known harnesses. Event names are stored as given, cut to 64 bytes.
- `hook.log` gets a line for an error, or an event that was not recorded. Ignored events, including unknown event names, get only their `ignored` row (and a `debug` line). Lines carry an error code and fixed text with the harness, event, and outcome, never payload, command text, a path, or an error's own message; a name that is not plain `[A-Za-z0-9._-]` is logged as `invalid`. Past 1 MiB the file is renamed to `hook.log.1`, replacing the previous copy, under a non-blocking lock so concurrent hooks rotate once; a failed log write is dropped, never sent to stderr.
- One deadline of 1 s bounds the whole hook run (§5's budget for the slowest paths): a watchdog logs one line naming the harness, the event, and the phase it was in, and exits 0, so stdin left open cannot hang the harness. It waits at most 100 ms for a stdout write in progress, so a harness that stops reading stdout cannot hang it either; the line then says the output may be incomplete. An event no adapter handles has its stdin drained and discarded, never parsed.
- Payload session and subagent IDs over 256 bytes or holding a control character are an `error`; `cwd`, transcript and tool directories are used only when absolute. A `hook_event_name` that does not match the event argument is an `error` for Claude Code and Muse; for Codex (not captured) it is compared ignoring case and separators, and a mismatch is `ignored`; a Claude Code `post-tool-use` without a `tool_response` object is a failed command.
- The plugin version is read best-effort from the manifest under `MUSE_PLUGIN_ROOT`, `CLAUDE_PLUGIN_ROOT`, or `PLUGIN_ROOT` (`.claude-plugin/`, `.muse-plugin/`, or `.codex-plugin/plugin.json`, key `version`). OpenCode has none yet.

**Budgets.** Measured by a `slow`-class benchmark test on every milestone that touches hooks:

| Path | Budget | Work allowed |
|---|---|---|
| `PostToolUse` / `execute.after` | < 100 ms p95 (FR-HOOK-7) | Parse, recognizers, at most one `git rev-parse` / `realpath`, one `BEGIN IMMEDIATE` transaction. No network. |
| `SessionEnd` | < 1 s (FR-HOOK-6) | One transaction; no process spawn. |
| `SessionStart` | < 1 s, so it stays inside the shortest end budget as well | One transaction, one `ps` for the PID start time, a context render from stored rows, one detached spawn (§5). |

As built (P04-TS05): `tests/hook_bench.rs` (`slow`) runs the built binary 200 times per case against a temporary database and asserts the budgets (`post-tool-use` p95 < 100 ms; `session-end` and `session-start` max < 1 s). Measured on macOS arm64, debug build, under `just test-slow` (beside the 16-process store test), 2026-11-14:

| Case | p50 | p95 | max |
|---|---|---|---|
| `post-tool-use` `Write`, a new file in a 10,000-entry directory | 16.4 ms | 18.1 ms | 24.8 ms |
| `post-tool-use` `git worktree add -b` (one combined `rev-parse`, one `show-ref`) | 28.2 ms | 33.4 ms | 94.4 ms |
| `post-tool-use` `ls` (no candidate) | 4.5 ms | 5.0 ms | 8.6 ms |
| `session-end` | 4.7 ms | 5.7 ms | 11.8 ms |
| `session-start` (empty context, no refresh) | 7.5 ms | 8.0 ms | 9.8 ms |

The debug build meets every budget, so V1's fallback (dropping the `rev-parse`) is not needed. `BROT_BENCH_BIN` points the test at another binary (for example the release build).

As built (P04-T02, P04-T03), the spawns per event, outside the transaction:
- Tool events: `git worktree add <path>` 1 `git` spawn; `git worktree add -b` 2; `git branch`, `git checkout -b`, `git switch -c` 2 each; `gh pr create` and file writes 0; any other command 0. Measured for all six git rules. The hook's `HookGit` answers `toplevel` and `common_dir` with one `git rev-parse --path-format=absolute --show-toplevel --git-common-dir`, kept per path for the process, so the branch that `git worktree add -b` makes reuses the worktree's query. A branch also needs its `show-ref`. When the combined query fails (a bare repository, a path inside `.git`), the single query runs, so no check weakens. Measured through a `PATH` shim in `tests/cli_hook.rs`.
- `SessionStart`: one `ps -o ppid= -o comm=` for the parent, a second one when the parent is a shell, and `ps -o lstart=` (the liveness port's own query, so the stored start time compares equal) only when the process is the harness's binary: at most 3. Measured: 1 for a parent that is not a harness, 0 for `SessionEnd` and tool events; the harness and shell cases (2 and 3) are derived from the code. An OpenCode fork also reads OpenCode's database once (§10.3). `SessionEnd` and every other event: no spawn.
- `[recognize]` is read only when a file write is a candidate. Shell commands are recognized without `recognize.cloud`, because a `CloudMatch` registers nothing until P06.

### 10.2 Calling context (FR-HOOK-5, D-14)

`ContextResolver` in core resolves the session in this order: `--session` flag → `BROT_SESSION` → `CLAUDE_CODE_SESSION_ID` → `CODEX_THREAD_ID` → `MUSE_SESSION_ID` → `OPENCODE_SESSION_ID` (OpenCode 2.3.0 sets it in the agent shell; captured, `tests/fixtures/hooks/opencode/tool.execute.after.shell-env.json`). The harness is taken from whichever source matched. A `--session` or `BROT_SESSION` value can be a `ses_<n>` ID or `<harness>:<harness-session-id>`.

When none is set:
- stdin is a TTY → actor `human`;
- otherwise → `unattributed`.

`--as-human` is accepted only with a TTY on stdin. `--on-behalf-of user` sets `agent-requested`. A session ID that resolves to no known session is registered on first use as `start_source=unknown`, so explicit registration never fails on a missed `SessionStart`. Inside `brot hook`, the payload's session ID is authoritative and the environment is ignored, with one exception: in a Muse subagent the payload's `session_id` is the child, and the parent is only in the hook's `MUSE_SESSION_ID` (captured; §10.3). Inside a Muse subagent's agent shell, `MUSE_SESSION_ID` is still the root session (`MUSE_THREAD_ID` is the child), so an explicit `brot` call there attributes to the root.

### 10.3 Per-harness mapping (FR-HOOK-11–19, gap table §5.2)

As built (P04-T01): this mapping follows the payloads captured in P04-TS01 (`docs/research/p04-hook-payloads.md`, disagreements D1–D17). Fixture paths are under `tests/fixtures/hooks/`. Codex rows are **documented, not captured**: they come from Codex's documentation, and their fixtures were written by hand.

| Harness | Events `brot hook` handles (FR-HOOK-19) | Session-link sources | Context out |
|---|---|---|---|
| Claude Code | `session-start`, `session-end`, `post-tool-use`, `post-tool-use-failure`, `subagent-start`, `subagent-stop`, `post-compact` | `spawned`: subagent events (`session_id` = parent, `agent_id` = child; `claude-code/SubagentStart.delegated.json`). `continues` on `/clear`: same-process rule (below). Fork: FR-HOOK-3 transcript read, best-effort. | `hookSpecificOutput.additionalContext` |
| Codex (documented, not captured) | same names | Subagent events: the docs say `session_id` = parent, `agent_id` = child (`codex/documented/SubagentStart.json`), but Muse, the same shape, puts the child in `session_id`. **Link direction unverified; no link is recorded**: both sessions are recorded, and no `spawned` link, until a capture. Fork: rollout `session_meta.forked_from_id` (JSON key ❓, FR-HOOK-3). | `hookSpecificOutput.additionalContext`; the FYI stays under its ~2,500-token cap by truncating to counts plus the first 10 items |
| OpenCode | `session-created`, `session-forked`, `execution-ended`, `session-deleted`, `tool-after`. The T4 plugin pipes the object OpenCode gave it, verbatim (the captured fixtures are those objects). `session-deleted` (`data.sessionID`) and an `execution-ended` interrupt with `data.reason: "shutdown"` are **not captured**: their field paths are inferred from the captured events. `location.shutdown`, the last event of a one-shot run, names no session and is not forwarded (D9): such sessions are ended by liveness (§10.4). | `spawned`: `parentID` on the child's `session.created` (`opencode/session.created.json`). The root's `session.created` is not delivered (D8), so the plugin sends a minimal `session-created` (`{"data":{"sessionID":…}}`) itself when it first sees a root session (`docs/hook-contract.md`); without it the root is first seen through a tool event and gets no session-start context. `forked_from`: not in any delivered input; the fork hook has only the new ID (`opencode/fork/session.hook.fork.json`, D16), so the parent comes from the plugin's optional `forkedFrom` field (`hook`), else from `session_v2.fork_session_id`, read only when it cannot write (below). | `{"context": …}`, which the plugin passes to `session.hook("context")` |
| Muse | same names as Claude Code; the mapping differs | `spawned`: subagent events, where `session_id` = `child_session_id` = the **child** and the parent is only `MUSE_SESSION_ID` (`muse/SubagentStart.delegated.json` and its `.env.json`; D2). Without `MUSE_SESSION_ID` the event is ignored. Reminder observers (`subagent_id` ending `-reminder`) are ignored (`muse/SubagentStart.reminder-*.json`; D3). Resume keeps the session ID (`muse/echo-provider/SessionStart.resume.json`; D17). Fork ❓. | `hookSpecificOutput.additionalContext` |

Tool and event fields, per harness:

| Harness | Shell tool | File-write tool | Created vs. edited | Failure | Transcript | Fixture |
|---|---|---|---|---|---|---|
| Claude Code | `Bash`: `tool_input.command`, `tool_response.stdout` | `Write`: `tool_input.file_path` (absolute) | `tool_response.type` = `create` / `update` (V3 closed) | `PostToolUseFailure`, no `tool_response` | `transcript_path` | `claude-code/PostToolUse.{bash-worktree,write-create,write-update}.json`, `PostToolUseFailure.bash-false.json` |
| Codex (documented) | `Bash`: `tool_input.command`; `tool_response` shape undocumented, so the command counts as failed unless it gives `exit_code: 0` | `apply_patch` is ignored: one patch can touch several files | not reported | `PostToolUseFailure` exists but its payload is undocumented | `transcript_path`, nullable | `codex/documented/PostToolUse.{bash-worktree,apply-patch}.json` |
| OpenCode | `shell`: `input.command`, `input.workdir`, `result.output.{output, exitCode}` | `write`: `input.path`, relative, with no base in the input; the plugin may add `directory` | only in result text; not used, so `unknown` (D5) | a non-zero exit is still `status: "completed"`, so failure is `exitCode != 0` (D10) | none | `opencode/tool.execute.after.{shell-worktree,shell-false,write-create}.json` |
| Muse | `bash`: `tool_input.command`, `tool_input.workdir`; `tool_response` is a JSON-encoded string with `exit_code`, `output` (D4) | `write_file`: `tool_input.path` relative, `tool_response.filePath` absolute | no flag; a patch with `oldLines: 0` is not taken as a create, so `unknown` (D5) | `PostToolUseFailure`, `error` is a JSON-encoded string | `null` in every event (D6) | `muse/PostToolUse.{bash-worktree,write-create}.json`, `PostToolUseFailure.bash-false.json` |

Inside a subagent, Claude Code tool events keep the parent `session_id` and add `agent_id` (`claude-code/PostToolUse.bash-ls.json`; D13); Muse tool events carry the child `session_id` (`muse/PostToolUse.bash-ls.json`). Both become `session` = parent, `subagent` = child. The Claude Code subagent tool is `Agent` (D13) and is not read. Neither harness requires `model` or `permission_mode` (D14).

- **Same-process `continues` rule (Claude Code, Codex).** `/clear` produces `SessionEnd reason=clear` for the old ID, then `SessionStart source=clear` for a new ID, from the same harness process. If the new session's `harness_pid` and `harness_pid_started` match a session that ended with reason `clear` in that same process, `brot` records `continues` with `link_source=inferred, rule=same-process-clear`. Two identical facts about one process are an exact reference, not a time-based guess. If either fact is missing, no link is made. That `/clear` gives a new ID with this event order is documented in `research/claude-code.md`; Codex's order is ❓ and is verified in P04 before the rule is enabled for Codex.
- **Recognizers (FR-OBJ-9, 9a).** These are pure functions in `core::recognize`. They tokenize the Bash command with `shell-words` and split on `&&`, `;` and `|`. They match `git worktree add`, `git branch <new>`, `git checkout -b`, `git switch -c`, and `gh pr create` (taking the PR URL from stdout). File writes come from the harness's file-write tool input path; only paths outside any git work tree and outside the exclusion list are kept. "New file, not an edit" is decided from the tool response where the harness reports it: only Claude Code does, with `tool_response.type` (V3 closed). Otherwise the recognizer registers nothing (no guessing): Muse and OpenCode writes are `unknown`. Cloud create commands come from configurable patterns (`recognize.cloud`), with none built in for v1. Every match registers with `source=hook`, `needs_validation`, and `origin=<event>:<rule>`.
  As built (P04), in `crates/core/src/recognize/`:
  - Two steps. `recognize_command` / `recognize_file_write` are pure and return candidates (type key, `RawLocator`, rule). `filter_candidates` takes the ports, canonicalizes each candidate on its own, and returns accepted and rejected (with a reason). It requires a branch's ref to exist, and a worktree's path to be the root of a linked worktree: `<root>/.git` is a file and the root's git dir lies under `<common>/worktrees/` (a submodule checkout and a `--separate-git-dir` primary checkout also hold a `.git` file), because `canonicalize` alone resolves any path to its enclosing work tree. `HookGit` reads the git dir in the same combined `rev-parse`, so the spawn counts are unchanged. A new branch's candidate is always `refs/heads/<name>`: git reads the name as a short name even when it starts with `refs/`. Rules: `git-worktree-add`, `git-worktree-add-branch`, `git-branch`, `git-checkout-b`, `git-switch-c`, `gh-pr-create`, `file-write`, `cloud`.
  - A quote-aware scanner finds words, operators (`&&`, `||`, `|`, `|&`, `;`, newline, `&`), redirections, comments and heredocs; `shell-words` unquotes each word. A command line over 64 KiB (`MAX_COMMAND_BYTES`) or with more than 256 simple commands (`MAX_SIMPLE_COMMANDS`) is not recognized, and directory tracking applies each `cd` in place, so the work is linear in the line. A failed command registers nothing, and neither does any git command when `GIT_DIR`, `GIT_WORK_TREE`, `GIT_COMMON_DIR` or `GIT_NAMESPACE` is set in the hook's own environment (`CommandCall::git_env`). `exit`, `return` and `logout` end recognition for the rest of the line, unless their status is a literal non-zero number (as built after the second review): such an `exit` that ran would have failed the line, so on a recognized line it did not run (`cmd || exit 1`). No argument, `0` (or a multiple of 256), a non-numeric literal and an expansion all stop it. `$"…"` is a double-quoted string. An unquoted heredoc whose body has a line ending in `\` makes the whole line unrecognized, because the shell joins those lines. A list holding `||` registers nothing, because exit 0 does not prove that any one command in it ran. A keyword, `{`, a subshell, a function definition or an expanded command name stops recognition for the rest of the line, because later lines may be a body that never ran. Known false-positive paths that remain: a command before `;` or `&`, or a pipeline member other than the last, may have failed while the line exits 0. When the object already existed (for example `git branch main; true`), it is registered, with `needs_validation`.
  - Registers nothing (no guessing): an expansion, glob or `~user` in a `git` command; a subshell; `sudo`/`env`/`command` and other wrappers, or `git` spelled by path; an option not on the rule's allow-list; `--git-dir`, `--work-tree`, `--namespace`, `--bare`, or a `GIT_DIR`-style assignment; `-B`, `-C`, `-f`, `--orphan` (may reset an existing branch); the implicit branch of `git worktree add <path>` without `-b`; `git branch -c`; `gh pr create` unless it is the only one in the line and its last command (the last pipeline member, nothing after it through `;`, `&&`, a newline or `&`), has no `--web`/`--dry-run`, its own stdout is not redirected (`>`, `>>`, `>|`, `&>`, `>&`, or any of them on fd 1), stdout does not say the pull request already exists, the last non-empty line of stdout is the PR URL, and no other distinct PR URL is printed. Because `gh pr create` is then the line's last command and prints its URL last, a URL that an earlier command printed (`gh pr view 7 …; gh pr create … >/dev/null`) is never taken.
  - Working directory: a `cd`/`pushd` holds for the rest of its `&&` list while no `||` precedes the later command. After `;`, a newline or `&`, in a pipeline, or after a command that may move it (`popd`, `source`, `eval`, a keyword, a subshell), it is unknown, and only absolute paths resolve. `git -C` is followed. A relative starting directory (Muse and OpenCode `workdir`) is unknown, like none; as built (P04 review, N1), it does not fall back to the session directory, which is used only when `workdir` is absent. `~` and a bare `cd` need the home directory as an input.
  - `recognize.cloud` matches return a separate `CloudMatch` (pattern, type, argv), not a candidate: a pattern gives no provider, account, region or resource ID for a `cloud` locator. A project file may not set `recognize.cloud` (`BROT203`).
  - Files: only `Created` registers; a relative path without an absolute base registers nothing. Excluded: `~/.claude`, `~/.codex`, `~/.config/opencode`, `~/.local/share/muse`, `~/.local/share/opencode`, `~/.cache`, `~/Library/Caches`, anything under `/tmp/claude-*` or `/private/tmp/claude-*`, and `recognize.file-exclude-prefixes` (`~/` expanded), compared on the typed and the resolved path. Without a home directory no file registers. "Inside a work tree" means an ancestor holds `.git`, as in §13.
  - Not built: FR-OBJ-9's "harness-native worktree creation", which this section does not describe, and implicit branch creation (`git checkout <remote-branch>`, `git switch <remote-branch>`, `checkout --track`).
- **Dispatcher (as built, P04-T02, P04-T03).** `core::service::hook::HookHandler` replaces `RecordOnly` in `brot hook`. Per event:

  | Event | Rows written |
  |---|---|
  | `SessionStart` (Claude Code, Codex, Muse `session-start`; OpenCode root `session-created`, `session-forked`) | The session, created or reopened: `start_source` and `start_cwd` only where still unknown, `transcript_path` once, `harness_pid` and `harness_pid_started` at every start (NULL when undetermined, §10.4), `last_event_at`. An `ended` session with the same ID (Muse resume, D17) is `active` again with its end facts cleared. Claude Code `source=clear`: the same-process `continues` link. OpenCode fork: `forked_from` from the records. |
  | `SessionEnd` (OpenCode `session-deleted`, `shutdown` interrupt) | `liveness=ended`, `end_reason`, `ended_at`. A second end keeps the first. Nothing is deleted. |
  | `SubagentStart` (OpenCode child `session-created`) | Parent (`start_source=unknown` if new) and child (`subagent`) sessions, `parent spawned child` (`hook`); an ended child is reopened. |
  | `SubagentStop` | The same link, then the child `ended` with reason `subagent-stop`; repeats change nothing (D3). |
  | `ToolUsed` | The acting session (the child inside a subagent, with the parent and the `spawned` link ensured from the same payload fields), then one registration per accepted candidate: `source=hook`, `origin=<event>:<rule>`, through `Services::record_registration`, the in-transaction half of `object register`, so idempotence, `needs_validation`, the revival of `cleaned`/`gone` objects and the `register` action are one implementation. |
  | `Compacted`, `ExecutionEnded` | `last_event_at` only. Compaction keeps the session ID, so no link; an OpenCode execution end leaves the session `active` (FR-HOOK-12). |
  | Ignored or unknown | Only the `hook_events` row. |

  Every session an event names is created on first sight, revived when `presumed-dead` (§10.4), and gets `last_event_at`. As built (P04 review, D3): a session that acts is alive, so an `ended` one is reopened by any event that names it (`active`, `end_reason` and `ended_at` cleared, as a resume), except its own `SessionEnd`; a `SubagentStop` reopens nothing, neither the child it ends nor the parent it names (P04 review, N3: reopening the parent would erase the end facts the same-process rule reads). `hook_events.session_id` is the parent for subagent start and stop, and the acting session for a tool use. A Muse reminder observer is filtered only on subagent events; its captured tool events (`submit_reminder_decision`) are untracked tools, so they register nothing and link nothing. A reminder that ran `bash` or `write_file` would be attributed to its own child session under the root.
  - Link rules: `spawned` is `payload.agent_id` (Claude Code, Codex), `env.MUSE_SESSION_ID` (Muse) or `payload.data.parentID` (OpenCode); `forked_from` is `opencode.session_v2.fork_session_id` (`inferred`); `continues` is `same-process-clear` (`inferred`). An event naming one session as both parent and child links nothing.
  - Same-process rule: Claude Code only (V2 is open for Codex; Muse `/clear` is uncaptured). The earlier session must be in the same harness, `ended` with reason `clear`, with the new session's PID and start time, and not already continued by another session. With none, or more than one, no link is made, so `A → B → C` in one process gives `B continues A` and `C continues B`. As built (P04 review, D2): an existing `continues` link disqualifies the earlier session only when the continuing session started at or after that session's current `ended_at`. A session reopened since (a resume keeps its ID) and cleared again is a candidate again, so `A → B`, then `A` resumed (in the same process or a new one) and cleared to `D`, gives `D continues A` as well.
  - FR-HOOK-3 readers: only OpenCode's, `SELECT fork_session_id FROM session_v2 WHERE id = ?` on `OPENCODE_DB` or `$XDG_DATA_HOME/opencode/opencode.db`, read-only, at a `session-forked` start (captured in the fork probe, D16; not documented by OpenCode). As built (P04 hardening): the read must never create, remove or modify a file in OpenCode's data directory, and a plain `SQLITE_OPEN_READ_ONLY` open does all three on a WAL database: it creates `-wal` (0 bytes) and `-shm` (32 KiB) when they are absent and leaves them behind, and when they exist it writes its read marks into `-shm` (measured while fixing this, with the then-current plain open; `tests/opencode_records.rs` now asserts that the immutable open below leaves every file byte-identical in those three states). So the database is read only when no `-wal`, `-shm` or `-journal` sits beside it, through a `file:…?mode=ro&immutable=1` URI that takes no lock and opens no side file; when side files exist the read is skipped. OpenCode keeps them while it runs, which is when a fork happens, so this read is best-effort and the link is normally missing. The explicit route is the plugin's: `session-forked` may carry a top-level `forkedFrom` (the parent session ID, which the plugin can ask OpenCode's own API for). When present it is recorded as `forked_from` with `link_source = hook`, `rule = payload.forkedFrom`, and the database is not touched at all. The Claude Code transcript's parent field, Codex's `forked_from_id` key and Muse's fork record are unverified (FR-HOOK-3 ❓), so those harnesses have no reader and link nothing. A failed read leaves the link out; the event still lands.
  - Atomicity: one event is one transaction. A candidate that does not canonicalize or fails a filter rule is dropped in `gather` and the others register (the event is `ok`); a store failure in `apply`, or an unreadable configuration when a file write is a candidate, rolls the whole event back and records it as `error`, logged with the error code only (a project file's path comes from the payload). The design names no partial success inside the transaction, with one exception (P04 review, D1): a session-start context that cannot be rendered (a stored row this binary cannot read) is skipped with its `last_fyi_at` stamp, and the session, its PID and its links still commit (FR-SES-6, since `SessionStart` is not redelivered). The event is `ok`, and `hook.log` gets the error code and "the session-start context was skipped". Rejected candidates are not logged: their reasons carry paths, and `hook.log` carries no payload-derived text.
  - Not built: a `CloudMatch` registers nothing (P06 adds the cloud locator). FR-HOOK-13 (a subagent stop derived from an OpenCode child's executions) is not derived: an execution end is not taken as the child's end. The session-start context is P04-T04 (§10.1).
- **OpenCode attribution (FR-HOOK-4).** The T4 plugin's `execute.before` hook prefixes the shell command with `BROT_SESSION=opencode:<sessionID> `. `brot` defines that exact format; T4 implements it. As captured (D7), OpenCode 2.3.0 already sets `OPENCODE_SESSION_ID` in the agent shell, and `brot` resolves it (§10.2), so the prefix is needed only for older OpenCode versions.

### 10.4 Liveness (FR-HOOK-2, FR-SES-4, FR-OBJ-4d)

At `SessionStart`, `brot` records the harness PID and its start time from `ps -o lstart= -p <pid>`. The harness PID is the hook process's parent (`std::os::unix::process::parent_id`, safe). If that parent is a shell (`ps -o comm=` is `sh`, `bash`, `zsh`, or `dash`), `brot` steps up one more level with `ps -o ppid=`. That the parent chain reaches the harness is **inferred, not documented**, for every harness (V8). If the resolved process is not a known harness binary, `harness_pid` stays NULL. Liveness then uses only transcript staleness and the native session lists, and the same-process rule (§10.3) never fires. `brot doctor` reports that per harness.

As built (P04-T03): the parent comes from a `ProcessPort` (`std::os::unix::process::parent_id`, then `ps -o ppid= -o comm=`). The command name is compared by its last path component, without a login shell's leading `-` (macOS prints `/bin/zsh`). Known binaries: `claude` for Claude Code, a `muse-bin-` prefix for Muse (D11). Codex (uncaptured, V8) and OpenCode (no hook process of its own) have none, so their `harness_pid` is NULL. The start time is the liveness port's `process_started`, so it compares equal later. A missing start time leaves both columns NULL.

A session is `presumed-dead` when all of these hold:
- the PID is gone, or its start time differs;
- the transcript mtime is older than `liveness.stale-after` (default 6 h);
- the harness-native list, where one exists, does not list it:
  - Muse: `muse sessions --json`;
  - OpenCode: `session_v2` in its DB, read only when the read cannot write (§10.3: no side files present; not built yet).

Liveness is checked by `doctor`, by `object clean`, and by `session list`. Hooks never check it. Presumed-dead sessions mark their related objects `orphaned`. Nothing is auto-cleaned or reassigned. `object adopt` / `session adopt` append `adopt` actions (FR-SES-7).

As built (P03):
- `LivenessPort` reports a process's start time, a file's mtime, and whether a harness's native list names a session. `liveness_check` computes without writing (for `doctor`); `liveness_apply` writes. `session list` runs `liveness_apply` first.
- Only `active` sessions are checked. As built (P03): `session list` reads `liveness.stale-after` from the configuration (default 6 h); a project file may not set it (`BROT203`).
- A `presumed-dead` session that acts again is alive. Any write whose caller resolves to it sets it `active` in the same transaction and clears `orphaned` on the objects in its scope, which now have an active session. A liveness pass never revives a session by itself. As built (P04 review, D3, N3): in hook mode an `ended` session that acts is reopened too, except by a `SessionEnd` for it or by any `SubagentStop` (§10.3).
- A failed check, a recorded PID without a recorded start time, a missing transcript path, or a missing transcript file keeps the session `active`. A session with no recorded PID is judged by the transcript and the native list alone, as above.
- The native lists for Muse and OpenCode are not read yet (formats ❓), so those checks fail and their sessions stay `active`.
- Objects are flagged `orphaned` only when a session goes from `active` to `presumed-dead`, and only those that are outstanding and in no remaining `active` session's scope. A later pass never flags them again, so adoption sticks. Flagging writes no action row, because an action would put the objects in the caller's scope.
- `object adopt` and `session adopt` need a calling session (`BROT201` without one). Each appends one `adopt` action per object, attributed to the caller, and clears `orphaned`. `session adopt` takes every object in the source session's D-21 scope, whatever its liveness, and refuses the caller's own session.
- `session link` needs a `human` caller (`BROT402` otherwise), which already requires a terminal on stdin (§10.2). It writes `link_source=human, rule='brot session link'`, is idempotent, and logs a `link` action with no object, also when the link already existed (`added: false`).

### 10.5 Hook presence and trust (FR-HOOK-9, 17)

`brot` never writes harness config. `doctor` reads it, from files only (the V6 decision below), and looks only for a brot hook declaration (`docs/hook-contract.md` §8):
- **Claude Code** (`CLAUDE_CONFIG_DIR`, else `~/.claude`): `settings.json` (`hooks`, `enabledPlugins`), the plugin registry `plugins/installed_plugins.json` (`plugins.<name>[] = {scope, installPath, version}`), and each installed plugin's `hooks/hooks.json`. A plugin's hooks run when `enabledPlugins.<name>` is `true`.
- **Codex** (`CODEX_HOME`, else `~/.codex`): `hooks.json` and `config.toml` (`[hooks]`, and trust in `[hooks.state."<path>:<event>:<n>:<n>"] trusted_hash`).
- **Muse** (`$XDG_CONFIG_HOME/muse`, else `~/.config/muse`; `$XDG_DATA_HOME/muse`, else `~/.local/share/muse`): `settings.json` (`hooks`, and plugin hook approval in `runtime_capabilities."plugin:<id>:hook:<hook-id>" = {enabled, trusted_definition_hash}`), the plugin registry `plugins/installed.json` (`plugins.<id> = {enabled, version, cache_path}`), and each plugin's `<cache_path>/.muse-plugin/plugin.json`.
- **OpenCode** (`OPENCODE_CONFIG_DIR`, else `$XDG_CONFIG_HOME/opencode`, else `~/.config/opencode`): the plugin files directly in `plugins/`.

"Firing" means a `hook_events` row within the last 24 h for that harness.

As built (P04-T05):
- **V6, decided: no harness command runs.** `claude plugin list --json` and `muse plugins` are not called: running a harness is out of bounds for `doctor`, and a harness command can write its own state (the Muse capture left `.lock` files in its plugin cache). Claude Code's plugin state is read from its registry and `settings.json` instead (the V6 fallback), and Muse's from `installed.json` and `settings.json`. The formats are those of the installed versions (Claude Code 2.1.325, Codex 0.169.0, Muse 1.4.20, OpenCode 2.3.0): Claude Code's from a one-time shape check on the development machine: the key names and value types of `plugins/installed_plugins.json` and `settings.json` (`enabledPlugins`, `hooks`), the listing of `~/.claude/plugins/`, and the top-level keys of the `hooks/hooks.json` of up to 40 installed plugins, reached through their `installPath` values (read, not printed); Muse's from the isolated plugin capture of P04-TS01, where approval was recorded in `settings.json` `runtime_capabilities` and no `trust.json` was written (the fixture README said otherwise and is corrected). Sanitized copies are in `tests/fixtures/harness-config/`.
- **The port.** `HarnessConfigPort` (core) is infallible and returns interpreted facts only: `declared`, `not-declared` or `unknown`; each declaration's path, plugin, version, brot events and consent; and the files read. The adapter (`src/harness_config.rs`) opens each file read-only, reads at most 1 MiB, reads at most 200 plugins, and writes, creates or repairs nothing. A reason is fixed text plus paths: a JSON or TOML parse error is never kept, because its text can quote the failing line and these files hold credentials. A matched command is never printed either, only the event name after `brot hook <harness>`. Values copied from a file into the report (plugin name, version, event name) are kept only as tokens of at most 64 characters of `[A-Za-z0-9._@:+-]`, else dropped. Plugin files found through a registry are reported by role and counted (`plugin_files_read`), not by path, because their paths list what else is installed; only a brot declaration's own path is reported.
- **Evidence rules.** `not-declared` only when every candidate file was read and understood (a missing file counts as read); a candidate that is unreadable, larger than 1 MiB, not valid JSON or TOML, or in an unexpected shape, with no declaration found elsewhere, gives `unknown` with that reason. "Installed" is never inferred.
- **Consent per harness.** Claude Code: `trusted` when `enabledPlugins.<name>` is `true`, `not-trusted` when `false`, `unknown` when the plugin is absent from `enabledPlugins`, `settings.json` cannot be read, or the install's scope is not `user` (project settings are not read). Codex: brot does not compute Codex's definition hash and the meaning of the `<n>:<n>` key parts is not documented, so trust is `not-trusted` only when `config.toml` records no `trusted_hash` at all, else `unknown`. Muse: per brot hook, approval is recorded when its `runtime_capabilities` entry is enabled with a non-empty `trusted_definition_hash`; all of them gives `trusted`, some `partly-trusted`, none `not-trusted`; a plugin disabled in `installed.json` is `not-trusted`. The hash is not compared with the current definition. Settings-file hooks (Claude Code, Muse) and OpenCode plugin files have no consent step: `not-applicable`. The harness-level value is the common value when every declaration agrees, and `mixed` otherwise, so a declaration that will not run is never hidden behind one that will; each declaration that is `not-trusted` or `partly-trusted` keeps its advice (P04 review G1). Claude Code's `disableAllHooks: true` in the `settings.json` brot reads is reported on the harness line and first in the advice (`hooks_disabled`); consent values are left as read. Only that one documented key is interpreted, and no capture confirms its effect.
- **The detection rule (P04 review G1, G2; P08-T03).** A shell `command` is scanned with the recognizers' shell scanner (`recognize::lex`): quoting, comments, operators, redirections and heredocs, so a redirection target or a heredoc body is never a command. It declares a hook only when `brot` is at a command position: the first word of a simple command, inside a `( … )` subshell too (followed to depth 8), after any unquoted shell keyword (`if`, `then`, `else`, `elif`, `while`, `until`, `do`, `{`, `!`), any unquoted `NAME=value` prefix and any of the wrappers `command`, `env` (itself followed by assignments), `exec`, `nohup`, `time`, each with only its no-argument options that still run the command (`command -p`; `env -i`, `-`, `--ignore-environment`; `exec -c`, `-l`, `-cl`, `-lc`; `time -p`; `--` for any); its last path component is exactly `brot`, followed by the words `hook` and the exact harness name. An argument vector is one command: `brot` is its program, or follows a wrapper with those options. An OpenCode file is tokenized as JavaScript with comments removed and regular-expression literals recognized; it declares the hook through a string literal that is itself such a command, an array literal whose leading string elements are such a vector, or a call whose first argument is a `brot` string and whose second is an array starting `"hook", "opencode"`, but none of these inside the arguments of a logging call (innermost enclosing call or function body is a call named `…log`, `…info`, `…warn`, `…error`, `…debug` or `…trace`; known limit: an arrow function's expression body inside one counts as logged). The logging rule applies to plain string and untagged template literals only: a tagged template (a template right after a name, `` $`…` ``) runs its text and counts wherever it appears; a template right after `)` or `]` may be tagged, so inside a logging call it gives `unknown` when it names brot. When the rule does not match but `brot` is a word (a run of `[A-Za-z0-9_.-]`, Unicode letters and digits included, that is exactly `brot`) in a hook command, a `command` array element, or an OpenCode string literal outside a logging call, the file gives `unknown` with the fixed reason "a brot command is present but not in a form brot can check", never `not-declared`; a shell string the scanner cannot follow counts the same way. A file with an unclosed string, template, comment or regular expression gives `unknown`. A cap (200 installs, plugins or plugin files) that stops the reading gives `unknown` unless a declaration was already found, never `not-declared`.
- **Known limits of the detection rule (P08 review).** Read as `declared` although brot may never run: a shell function named `brot` defined in the same command; a `then` that follows a command other than `if` (keywords are not checked against the grammar); an OpenCode string outside a logging call that is never run (`throw new Error("brot hook opencode failed")`). Read as `unknown` although brot runs: `$(brot hook …)`, backticks, and a `case` arm (the scanner does not follow them). Read as `not-declared`: an OpenCode plugin that never spells `"brot"` as a string literal.
- **Paths taken from registries (P04 review G4).** The `installPath` of a Claude Code install and the `cache_path` of a Muse plugin are followed wherever they point, outside the harness directory too (absolute paths, `..`, symlinks), because locally developed plugins live elsewhere. brot reads only `<installPath>/hooks/hooks.json` and `<data>/<cache_path>/.muse-plugin/plugin.json` there, checks first that each is a regular file (a FIFO or device is never opened, and the open is non-blocking), reads at most 1 MiB of it, and never quotes it; such a file is reported by role, not by path, unless it holds the brot declaration.
- **Terminal output (P04 review G6; P08 review).** The table replaces every control character in a row by `?`, a newline included, because its values come from database rows, harness files and the environment: only doctor's own line ends are newlines, so a file name or install path holding a newline cannot forge a row.
- **Not read** (read less): project-level settings, managed hooks (Muse `managed_hooks_path`, Codex `requirements.toml`), Codex plugins, plugin `hooks` entries inside a plugin manifest, OpenCode plugins listed by package name in `opencode.json`, and OpenCode plugin directories. When events arrive from a harness whose declaration was not found, the report says the hook is declared somewhere brot does not read.

---

## 11. Cloud resources (FR-CLOUD)

- **Storage.** Cloud objects store their identifiers (§2), plus `delete_command` and an optional `check_command`, both as argv JSON arrays.
- **Who may set a check command.** Only a `human`-trust call may set or change `check_command` (FR-CLOUD-7a). Any other trust level gets `BROT402`, exit 4 (authorization required, R6.1).
- **How it runs.** `CommandPort` runs the check command as an argument vector: no shell, null stdin, a timeout (default 30 s), and output captured to the action log only.
  - Exit 0 means the resource exists.
  - Exit 1 means it is gone.
  - Anything else, or a timeout, means unknown.
  - Every run appends `check-run`.
  - It never runs inside a hook: it is not in the hook code path, and a test asserts that.
- **Clean and mark-cleaned.** `object clean` prints `delete_command` (to stdout as the result) and never executes it. `object mark-cleaned` runs the check command first when one exists (FR-CLOUD-5, 6, FR-OBJ-12).
- **Built-in provider checks (FR-CLOUD-4).** These can arrive later as new `ObjectType` implementations or new `evaluate` conditions without a schema change, because `objects.type`, `blockers.condition`, and `delete_command` are open text columns.

As built (P06; built before P05, so `object clean` handles only cloud objects until P05):
- **Storage.** No migration: migration 1 already has the three columns. `ObjectRow.commands` (`ObjectCommands`) carries them through both stores, the export and the in-memory import, and one new store primitive, `set_commands`, writes all three (store contract case `commands_round_trip`). The commands are stored as JSON text exactly as written.
- **Command-line form.** `--delete-command` and `--check-command` take the argument vector as a JSON array of strings (§12.1a): non-empty, a non-blank first element, no NUL byte. A shell command line is refused with `BROT201`, so nothing is ever split, quoted or expanded. `--check-timeout` takes a duration (`30s`, `2m`), more than 0 and at most 10 minutes, stored in milliseconds; without one the run gets 30 s. A timeout without a check command is `BROT201`.
- **Registration.** `object register --type cloud` takes either the positional `provider/account/region/resource-type/resource-id` locator or the five flags `--provider`, `--account`, `--region`, `--resource-type`, `--resource-id` (all required together; the first four may not contain `/`, the resource ID may). A new cloud object needs `--delete-command` (FR-CLOUD-3, "supplied at registration"), else `BROT201` and nothing is written. Registering an existing object again without a command flag keeps its commands. Command flags on another type are `BROT201`. As built (review F10): an `unattributed` or `hook` caller cannot register a cloud object at all, since it needs a delete command such a caller may not set: one `BROT402`, with or without `--delete-command`. As built (round 2, N6): an `unattributed` or `hook` caller re-registering an existing cloud object with no command flag is accepted, as FR-HOOK-5 says (a registration is added; `needs_validation` follows the §3.4 rule); only a new cloud object, or any command flag from such a caller, is refused.
- **Who may set them.** A check command or its timeout, at registration or with `object update`, needs a `human` caller (FR-CLOUD-7a): every other trust level, including an agent re-registering with the same command, gets `BROT402` (exit 4) before anything is written. The requirements are silent on the delete command; since it is only printed, any explicit caller (agent or human) may set or change it, and `hook` or `unattributed` gets `BROT402`; `db import` of an export holding delete commands needs an explicit caller too (review F9). Limit of the human-only gate (review F3): "human" means stdin is a terminal (D-14, FR-HOOK-5). A process that runs brot inside a pseudo-terminal passes it: that route stays a documented limit of D-14. A direct write to the database file passes no gate, but since round 2 the command it writes never runs: no `update` action on this machine set it, so it reads "not recorded" (below). That refusal catches a write that leaves the action log alone. A writer who also inserts a matching `update` row into the action log gets past it and is reported as the trust that row claims (review round 3): the database file is not protected against a process that can write it, and brot does not claim otherwise. Each change appends one `update` action naming the changed fields. Clearing a check command is not built: a human replaces it.
- **Where a check command runs.** Only where FR-CLOUD-6 names: an on-demand `blocker evaluate`, `doctor --fix`, and `object mark-cleaned`. The `CommandPort` is not part of `Ports`, `EvalPorts`, `Services` or the hook's ports; those three calls receive it as an explicit `Checks::Run(port)` argument, and every other call has nothing to run it with. `brot hook` never constructs the adapter, and `main` does not construct it for the session-start refresh child either.
- **Session-start refresh (decision).** FR-CLOUD-6 lists the places a check command runs and FR-CLOUD-7d forbids running one inside a hook; the refresh a session-start hook starts is not on the FR-CLOUD-6 list, so it runs none. `blocker evaluate --trigger session-start` leaves `cloud-gone` blockers out entirely (not evaluated, their state and last result unchanged), and a `cloud-gone` blocker alone does not make the hook start a refresh. NFR-2 clause (a) still allows cloud state checks from that refresh in principle; this design runs none there.
- **Report-only `doctor` (decision).** Every run appends `check-run` (FR-CLOUD-7f), and a report-only `doctor` writes only its `doctor` action (FR-STAT-9), so it runs no check command: the existence of a cloud object with one, and its `cloud-gone` blockers, are `unknown` with the reason "check commands run only with --fix", and the table adds `note: its check command was not run: …` under the object. `doctor --fix` runs them, and a cloud object whose check says gone becomes `gone` by the §8.3 rules. Check commands are network checks, so `--fix` runs none either when `evaluate.triggers` leaves out `on-demand` (same note). An existence check runs only for an `active`, `blocked` or `ready` object, the statuses its answer can change (§8.3); with the whole machine in scope the FR-STAT-10 warning counts those commands too ("evaluating N checked blockers and M check commands; this makes network calls").
- **Scope and repetition.** `cloud-gone` names a cloud object by locator; its check command runs only when that cloud object is itself in the evaluated scope (`blocker evaluate`'s scope, or `doctor`'s), otherwise the result is `unknown` ("no cloud object … is in the evaluated scope"). Within one call each object's command runs at most once, so `doctor --fix` checks an object once for its existence and its blockers together.
- **Running.** `SystemProcess` (`src/command.rs`) spawns `argv[0]` with the rest as arguments, null stdin, piped stdout and stderr drained on their own threads with only the first 4096 bytes of each kept (`CHECK_OUTPUT_LIMIT`), and the child as the leader of a new process group. At the timeout, or when SIGINT, SIGTERM or SIGHUP is pending, the group gets SIGKILL through the system `kill -KILL -- -<pgid>` (`unsafe_code` is forbidden, so `kill(2)` cannot be called), then the child is killed and reaped within 2 s. As built (review F16): the `kill` program's exit status is checked; when no `kill` program succeeds, or the child is not reaped in time, a timed-out run ends `kill-failed` (unknown, logged); an interrupted run stays `interrupted` either way, so it still aborts. The working directory and the environment are the caller's; the program is an absolute path (below), so neither picks what runs. Not covered: a descendant that left the group (`setsid`) survives; after a normal exit, a background descendant is not killed and its pipes are read for at most 200 ms more; an executable text file with no `#!` line is run by `/bin/sh` (the C library's fallback, review F12): its arguments are still never parsed by a shell.
- **Results.** Exit 0 is `exists`, 1 `gone`; any other status, a signal, the timeout, an interrupt, a program that cannot start, a refused program, or a failed kill is `unknown` with the reason. Because exit 1 means gone (FR-CLOUD-6) and most provider tools also exit 1 for an expired login or a network error, a check command should never be a raw provider call such as a `describe`: wrap the tool in a script that exits 1 only when the resource is confirmed absent (for example, when the tool's own output says "not found") and exits 2 for anything else. No hint, help text or example in brot shows a raw provider call as a check command. `cloud-gone` is true on gone and false (with the reason) on exists.
- **Logging.** Each run appends a `check-run` action in a write of its own, right after the run ends, so it is logged even when the calling command later refuses (`object mark-cleaned` finding the object still present). Its detail: `argv`, `exit` (the status, or `"timeout"`, `"signal"`, `"interrupted"`, `"not-started"`, `"refused"`, `"kill-failed"`), `cwd` and `program` (the working directory and the program as resolved, symlinks followed; `null` when it never started), `duration_ms`, `result` (`exists`, `gone`, `unknown`), `purpose` (`blocker-evaluate`, `doctor`, `mark-cleaned`), the bounded `stdout` and `stderr`, `output_truncated`, and `error` when there is one. The output goes nowhere else: not to brot's stdout or stderr, not to `hook.log`. A `check-run` names the caller's session only when it is already stored (`mark-cleaned` creates it, as its own write would). As built (review F5): the entry goes through `Store::write_record`, which a pending signal does not refuse and which is not the command's committed write, so exactly one entry is written for every run, an interrupted one included (`exit: "interrupted"`), and brot still exits with the signal's status (130, 143, or 129 for SIGHUP, `BROT903`). An interrupted run aborts the operation: `object mark-cleaned` and `doctor --fix` change no status and write nothing else; it is never taken as "no answer", which would have let `mark-cleaned` clean the object. No later command starts: `SystemProcess` starts nothing while a signal is pending, and `doctor` checks no further object. Before each run, one warning line names the command and who set it (below).
- **`object mark-cleaned`.** The caller is resolved first, read-only, so an unknown `--session ses_<n>` is `BROT301` before anything runs; a `keep` or `cleaning` object is refused before its check command could run. With a check command: gone is cleaned and verified, exists is `BROT503` with the run recorded and the status unchanged, unknown is cleaned as unverifiable. Without one, the result is unverifiable as before.
- **`object clean` (P06 scope).** For a cloud object it prints the stored delete command as one line that, pasted into sh, bash or zsh (history expansion included), runs exactly the stored argument vector (review F1: an argument stays bare only when it is non-empty and made of `A-Z a-z 0-9 _ @ % + : , . / -`, otherwise it is single-quoted, `'\''` for a quote, `''` when empty), then who set it (`set by: …`, below) and the follow-up `then: brot object mark-cleaned <id>`. As built (round 2): a paste line is printed only when every character of every argument is printable ASCII (0x20 to 0x7E), an allow-list that needs no locale handling; for any other character (control, invisible, direction-changing, or any non-ASCII letter) no paste line is printed: the output says the command cannot be shown on one line and points to `-o json`, where `command` is `null` and `delete_command` is exact. `object view` and the pre-run notice follow the same rule. A pasted line is still read by the person's own shell, so its aliases (including zsh global aliases), functions and builtins apply to the bare words in it (review N4); `-o json` is the exact form. It runs nothing, writes nothing (no action), and leaves the status unchanged. `--dry-run` prints the same text. It refuses a `cleaning` object (`BROT508`) and, with `BROT503`, a `cleaned`, `gone` or `keep` object, one with open blockers or `needs_validation`, and one with no delete command (an object registered before P06), whose hint says to set one with `object update --delete-command`. Every other type is `BROT201`: cleaning it arrives with P05. No `--force`, `--mode` or other §9 flag is accepted yet.
- **Import (decision).** `db export` keeps check commands. `db import` drops every `check_command` and `check_timeout_ms` before loading, because brot runs a check command and FR-CLOUD-7a demands that a human set it on this machine; an untrusted-until-confirmed flag would need a new column. The report lists the objects (`check_commands_dropped`; the table prints one line each), and the `import` action's detail keeps each dropped argument vector so a human can set it again. Delete commands are imported unchanged.
- **Configuration.** No configuration key sets, changes or supplies a check command or its timeout; such a key is an unknown key, `BROT203`, in every layer (`no_file_can_supply_a_check_command_or_its_timeout`).
- **Output.** `object view` shows `delete_command`, `check_command` and `check_timeout_ms` (JSON fields absent when unset; table lines `delete command:` and `check command: … (timeout …)`). `object clean` in `json` is `{"clean": {object, delete_command, command, then, executed: false}}`, the same object in `jsonl`, and the ID in `name`. Table lines from stored commands replace control characters with `?`, as the `doctor` table does; a newline inside an argument also becomes `?`, so it cannot add a line.
- **Hook isolation (P06-TS03).** `tests/hook_no_commands.rs` destructures `HookHandler`, `Services`, `Ports`, `HookPorts` and `EvalPorts` field by field, so a new field (a command port among them) breaks the build there; it also fails if a module on the hook path (`src/hook.rs`, `src/refresh.rs`, `core::hook`, `core::recognize`, `service::hook`, `service::fyi`, `service::liveness`) names the port, its adapter or fake, `Checks`, or a call that takes one, and if anything but `main` names `SystemProcess`. `tests/cli_cloud.rs` checks at run time that the session-start hook and its refresh run no check command.
- **Program path (review F2).** A check command's program must be an absolute path: a bare name, `./x` or `a/b` is `BROT201`, with a hint pointing at `command -v`. A stored one that is not absolute (written before the rule, or into the database file) never runs: the result is `unknown`, never `gone`, and the refusal is logged as a `check-run` with `exit: "refused"`. The delete command is not affected; brot never runs it. The rule covers the program only (round 2, F2 residual): an interpreter's script argument (`["/bin/sh","./check.sh"]`) or `["/usr/bin/env","name"]` still resolves against the working directory and `PATH` at run time; the `check-run` row records the directory (`cwd`). Whether check commands should run in a fixed directory is P09-T04.
- **Who set a command (review F3, F4).** No column records it; it is derived from the action log: the newest `update` action naming the field, if the value it set is still the stored one, else "not recorded" (never the object's `(human)` label). `object clean` prints `set by: <trust>[, session <id>], at <time>` (JSON `set_by`, `null` when not recorded), and, when the setter is not a human but an earlier setter of that object's delete command was, a `note:` line (JSON `earlier_human_set_by`). Before each check command runs, one warning line through the warning sink says `running the check command of <id>: <command> (set by: …)`; `-q` drops it in `doctor --fix`, `object mark-cleaned` and `blocker evaluate` alike (round 2). An action that came in with `db import` is reported as `imported by <trust>[, session …], at <time>` from the newest `import` action, never with the imported row's own trust, and is not counted as an earlier human setter (round 2, N5). An action came in with an import when it is older than the newest `import` action (`db import` loads only into an empty database and appends its own action last) or when its `machine_id` is not this database's; the machine ID alone is not the test, because it is text inside the export file, which whoever prepares the file can set. A command the caller names in `object update` or a re-registration is logged even when its value is unchanged, if no action on this machine records that value (it reads "not recorded" or imported): that is how a person confirms a check command brot refuses to run, and it happens once, since a recorded value is not logged again.
- **Unrecorded check commands never run (round 2, F3 decision).** A case matrix in the shared store contract (`store/contract/cloud.rs`, both stores) shows that no legitimate operation makes a check command a human set through brot read "not recorded": an agent re-registering the object or changing only its delete command, a human changing only the timeout, `db prune` of other objects (it removes only the pruned objects' actions), and a ~1 MB argument vector (the detail is stored whole). After `db export` and `db import` the check commands are gone, so there is nothing to run; putting one back by hand matches only an imported action. So a stored check command whose setter is not recorded, or recorded only by an imported action, never runs: the result is `unknown`, never `gone`, with one `check-run` row (`exit: "refused"`) whose reason says how to set it again (`brot object update <id> --check-command …` as a human). No trust levels are compared; an agent may still replace a delete command (owner decision).
- **Import validation (review F15).** Both stores refuse an import row whose `delete_command` or `check_command` is not null or the JSON text of an argument vector, or whose `check_timeout_ms` is not null or a positive integer (`dbio::check_command_columns`, in the contract suite).
- **A run that never started (round 2, N7).** When a signal is already pending, `SystemProcess` starts nothing (`CommandExit::Cancelled`): no `check-run` row is written and the operation stops with the signal's status. `Store::write_record` commits whatever its closure writes with the entry, including a first-seen caller's `sessions` row under `object mark-cleaned`.
- **Not built.** Hook registration of cloud objects from `recognize.cloud` matches (a pattern gives no locator; a `CloudMatch` still registers nothing). Deferred to P09 (released `v0.4.1` code): database, backup and export files are created mode 0644, not 0600 (review F13), and the shared row writer replaces control characters but not the invisible and direction-changing code points (F14; command lines already refuse them, above).

---

## 12. CLI interface (the `cli-standards` plan-mode spec)

Per the `cli-standards` skill (plan mode), this section is the interface spec, and `CONFORMANCE.md` is the seeded conformance note.

| | |
|---|---|
| Standard | CLI Design Standard v1.4.14 (`~/c/cli-standards/cli-design-standard.md`) |
| Profile | Standard (noun-verb, R1.1). Appendix A does not apply: more than 7 commands over several resources. |
| Tier | `standard` (a team tool; private repo). The publishable delta (R9.14 fixtures) is listed in `CONFORMANCE.md`. |

### 12.1 Command tree

| Command | Purpose | Requirement |
|---|---|---|
| `brot object register <locator> --type T` | Register or merge an object (idempotent) | FR-OBJ-1, 2, 5, 8, 10 |
| `brot object list` | Outstanding objects in scope, grouped by status (`--status`, `--type`, `--all`, `--session`) | FR-STAT-1, 2, FR-OBJ-13 |
| `brot object view <id>` | One object: registrations, trust, blockers, links, notes, history | FR-OBJ-3, 11 |
| `brot object update <id> [--status keep]` | Change fields; `keep` pins an object | FR-OBJ-4 |
| `brot object note <id> --text T` | Append a note | FR-OBJ-3 |
| `brot object link <id> --depends-on <id>` | Add a dependency | FR-OBJ-6 |
| `brot object validate <id> [--keep]` | Clear `needs_validation` | FR-OBJ-5b |
| `brot object adopt <id>` | Adopt one object | FR-SES-7 |
| `brot object clean <id>…` | The safe delete pipeline (§9) | FR-DEL-* |
| `brot object mark-cleaned <id> [--note]` | Record a clean done outside `brot` | FR-OBJ-12 |
| `brot object restore <id>` | Restore from quarantine | FR-DEL-11 |
| `brot blocker add <obj-id> (--condition C --ref R \| --text T [--ref R])` | Add a checked or agent blocker | FR-OBJ-6, 7, 7a |
| `brot blocker list [--mine]` | Unresolved blockers; `agent` kind first. As built (v0.2.1): blockers on a `cleaned` or `gone` object are not listed. They stay open, `object view` shows them, and they apply again if the object is registered again; brot never resolves a blocker on its own | FR-OBJ-7d |
| `brot blocker resolve <id> [--note]` | Mark resolved | FR-OBJ-7b |
| `brot blocker evaluate` | Evaluate checked blockers in scope (also the detached session-start child) | FR-STAT-5, 6, 8 |
| `brot session list` / `view <id>` | Sessions with liveness and cleanup state | FR-SES-1–5 |
| `brot session adopt <id>` | Adopt every related object of a dead session | FR-SES-7 |
| `brot session link <src> --continues\|--forked-from\|--spawned <dst>` | Human-only manual link | FR-SES-3 |
| `brot quarantine list` / `purge [--older-than D]` | Quarantine area | FR-DEL-11 |
| `brot db export [--output-file P]` / `import --file P` / `prune --cleaned-before D` | Backup and pruning. As built (P03): the export is one JSON document (`format = "brot-export"`, `format_version = 1`, `schema_version`, `brot_version`, `exported_at`, `machine_id`, and every table as rows of column → value, so a column no service reads yet still round-trips). `import` loads only into a database whose tables other than `meta` are empty; the export's schema version may be older, back to the oldest version whose rows still fit unchanged (v1, since migrations 2 and 3 add only a trigger and indexes), but never newer; it keeps the target's `meta` and appends an `import` action. `prune` takes objects that are `cleaned` or `gone` with a newest action before the date (no action: not taken), except those a surviving object depends on, those an open `object-cleaned` blocker names, and those with a `pending` or `held` quarantine item; at delete time it also spares any object whose rows changed since the export. A real prune needs `--yes` (else `BROT205`) and an agent or human caller (else `BROT402`), saves a full export to `backups/brot-export-<ts>-<pid>.json` beside the database first, and deletes in one transaction that sets and clears `prune_in_progress`. IDs are never reused: before deleting, prune records the highest ID of `objects`, `blockers`, `sessions`, `registrations`, `notes`, and `action_log` under `meta` keys `id_floor.<table>`, and every insert into those tables assigns `max(MAX(id), floor) + 1`. `import` carries the `id_floor.*` keys (the only `meta` keys it imports); an export without them still loads | NFR-STO-4, 7 |
| `brot doctor [--fix] [--discover] [scope flags]` | Recompute and reconcile; the R9.10 diagnostics command | FR-STAT-3, 9, 10 |
| `brot hook <harness> <event>` | Harness entry point; hidden from the top-level command list, documented in `brot help hook` | FR-HOOK-1 |
| `brot config view [--show-origin]` / `validate` | R5.7, R5.8 | NFR-3 |
| `brot completion <shell>` | `clap_complete` (R60) | NFR-4 |

As built (P03), FR-OBJ-5c: `blocker list` (default scope, `--mine`, `--session`, or `--all`) also lists validation work after the blockers. Validation work means objects in the same scope with `needs_validation` set, except `cleaned` or `gone` ones. Output by format:
- table: one object line per object, followed by `auto-detected; verify before cleanup`;
- `-o json`: a `needs_validation` array beside `blockers`, present only when non-empty; each entry is the object's fields plus `"kind": "needs-validation"` and `"label"`;
- `jsonl`: the same entries as lines after the blocker lines, told apart by `kind`;
- `name`: blocker IDs only.

Global flags (R4.1, R4.4, R4.5): `-h/--help`, `-V/--version` (`-o json` gives `{"version","commit","built"}`, T4 DEP-08), `-v/--verbose` (repeatable), `-q/--quiet`, `--debug`, `--config <path>`, `-o/--output table|json|jsonl|name`, `--json`, `--no-input`, `--session <id>`, `--as-human`, `--on-behalf-of user`. Command-local safety flags are `--dry-run`, `-f/--force`, `--force-agent`, `--reason`, `-y/--yes`, and `--mode`.

The machine formats `json`, `jsonl`, and `name` are stable within a major version (R7.2, FR-STAT-4). The JSON schemas are `insta` snapshots, so a change shows up in review.

The `table` format replaces every control character in a row by `?`, a newline included (P08-T04): its values (object locators, notes, blocker text and references, registration origins, session IDs, reasons) come from database rows and files, so none can move the cursor or forge a row. `json` and `jsonl` keep the exact values, escaped by the JSON encoder; `name` prints IDs only. The `doctor` table does the same (§10.5).

### 12.1a Command-local flags

Every flag is long-form kebab-case (R3.3). Short letters are only the reserved ones (R3.4). No boolean defaults to true, so no `--no-` negation is needed (R3.6). Repeatable flags take one value per use (R3.7).

| Command | Flag | Type / default | Notes |
|---|---|---|---|
| `object register` | `--type` | `file\|directory\|worktree\|branch\|pr\|cloud\|custom`, required | — |
| | `--subtype` | string | `custom` only |
| | `--repo`, `--remote` | path, name | `branch`; the remote URL is read from git |
| | `--note` | string | Appends a note in the same action |
| | `--blocked-by-pr`, `--blocked-by-path`, `--blocked-by-object` | exact reference, repeatable | Shorthand for `blocker add` |
| | `--provider`, `--account`, `--region`, `--resource-type`, `--resource-id`, `--delete-command`, `--check-command`, `--check-timeout` | cloud fields (P06) | Command flags take argv as a JSON array string, never a shell string. As built (P06): the five locator flags replace the positional locator (which is then optional) and conflict with it; `--check-timeout` is a duration, at most `10m`; §11 |
| `object list` | `--status`, `--type` | enum, repeatable | — |
| | `--all`, `--session <id>` | scope (FR-OBJ-13) | `--session` is the global calling-session flag; `--all` widens past it (not rejected) |
| | `--sort-by` | `id\|status\|updated` (default `id`) | R7.11 |
| `object update` | `--status keep\|active` | enum | Other statuses are set only by `brot` |
| | `--delete-command`, `--check-command`, `--check-timeout` | as for `register` (P06) | As built (P06): at least one of these or `--status` is required; `--status` cannot be combined with them; §11 |
| `object validate` | `--keep` | bool | — |
| `object clean` | `--mode` | `quarantine\|trash\|hard` | Defaults from config (§13). As built (P06, before P05): `object clean <id> [--dry-run]` only, for cloud objects (§11); the other flags arrive with P05 |
| | `--dry-run`, `-y/--yes`, `-f/--force`, `--force-agent`, `--reason <text>`, `--fail-fast` | bool / string | §9 stages 7–9; R6.3 |
| `object mark-cleaned` | `--note` | string | — |
| `blocker add` | `--condition`, `--ref`, `--text`, `--base` | §12.1 | `--condition` with `--ref` gives a checked blocker; `--text` gives an agent blocker. As built (P03): references are canonical (FR-OBJ-7). `branch-merged` resolves `--ref` like `object register --type branch` (repository from the cwd, a local branch only) and stores `<ref> at <tip-sha> [(already merged)] into <base> in <common-git-dir>`: the branch must exist, its tip is recorded, and `(already merged)` marks a tip the base already contained when the blocker was added, which also prints a `warning:` line on stderr and a `hints[]` entry `{"kind": "branch-not-ahead", "message": …}` in `blocker add --json`, absent when there is no hint (`-q` drops the stderr line). References without ` at <tip-sha>` still parse and evaluate by ancestry alone; `--base <branch>` (`branch-merged` only) names the base, else git's recorded `refs/remotes/origin/HEAD`, else `BROT201`. The base is resolved once, at add time. `cloud-gone` must be a cloud locator (`BROT201` otherwise) |
| `blocker list` | `--mine`, `--all`, `--session <id>` | scope | — |
| `blocker resolve` | `--note` | string | — |
| `blocker evaluate` | `--session <id>`, `--all`, `--trigger <name>` | scope / enum | `--trigger` is set by the session-start child |
| `doctor` | `--fix`, `--discover`, `--object <id>`, `--session <id>`, `--type <t>`, `--all` | FR-STAT-10 | — |
| `quarantine purge` | `--older-than <dur>`, `--dry-run`, `-y/--yes` | default = retention | — |
| `db export` | `--output-file <path>` | `-` = stdout (R3.2) | — |
| `db import` | `--file <path>` | `-` = stdin (R3.9) | — |
| `db prune` | `--cleaned-before <date>`, `--dry-run`, `-y/--yes` | required date | Exports first (NFR-STO-7) |
| `config view` | `--show-origin` | bool | R5.7 |

### 12.2 Requirement spellings → canonical commands (D-22)

| Spelling in `docs/requirements.md` | Canonical command |
|---|---|
| `brot status` | `brot object list` |
| `brot blocked` | `brot object list --status blocked` |
| `brot blockers --mine` | `brot blocker list --mine` |
| `brot blocker resolve` | `brot blocker resolve` (unchanged) |
| `brot clean` | `brot object clean` |
| `brot mark-cleaned` | `brot object mark-cleaned` |
| `brot validate` | `brot object validate` |
| `brot adopt <object-id or session-id>` | `brot object adopt` / `brot session adopt` |
| `brot restore` | `brot object restore` |
| `brot purge` | `brot quarantine purge` |
| `brot export` / `brot import` | `brot db export` / `brot db import` |
| `brot prune` | `brot db prune` |
| `brot doctor`, `brot hook <harness> <event>` | unchanged |

### 12.3 Domain verbs (R2.1)

R2.1 allows a domain verb when no core verb fits. Each verb below is either industry-established or justified here; the one SHOULD waiver is listed in `CONFORMANCE.md`.

| Verb | Why not a core verb |
|---|---|
| `register` | `create` would imply `brot` makes the thing; `brot` records an existing thing. |
| `clean` | **Waived R2.1** in favor of `delete`. Cleaning a PR closes it, cleaning a cloud object prints a command, and cleaning a file may quarantine it. `delete` would misdescribe three of the seven types. |
| `mark-cleaned`, `validate`, `adopt`, `resolve`, `evaluate`, `note`, `link` | Domain actions with no core equivalent. |
| `restore`, `purge`, `prune`, `export`, `import` | Established verbs (R2.1 names `export`/`import`). |

---

## 13. Configuration and paths (NFR-STO-5, R5.1–R5.4, R57)

| Item | Location |
|---|---|
| Database | `$XDG_DATA_HOME/brot/brot.db` (default `~/.local/share/brot/brot.db`); `BROT_DB` overrides |
| Quarantine, migration backups | `$XDG_DATA_HOME/brot/quarantine/`, `…/brot/backups/` |
| User config | `$XDG_CONFIG_HOME/brot/brot_config.toml` |
| System config | each `$XDG_CONFIG_DIRS/brot/brot_config.toml` |
| Project config | nearest `.brot/brot_config.toml` walking up from cwd, stopping at the repository root (R5.2) |
| Hook log, crash record | `$XDG_STATE_HOME/brot/hook.log`, `…/brot/crash.jsonl` (R67's crash-record slot, now located by R57's state dir) |

Paths are resolved by one `Dirs` value built once with `etcetera` 0.11.0 `choose_base_strategy()` (R57). On macOS this still gives the XDG paths above, as NFR-STO-5 requires.

**Precedence (R5.1)**, highest first: flags, then environment, then project config, then user config, then system config, then built-in defaults.

Environment variables are a curated set (R5.4): `BROT_DB`, `BROT_CONFIG`, `BROT_SESSION`, `BROT_OUTPUT`, `BROT_LOG_LEVEL`.

**Safety rules on merging** (documented per R5.1's "different merge strategy" allowance):
- `deny.paths` and `deny.prefixes` arrays **concatenate** across every layer, on top of the built-in list. Only the user and system config files may set `deny.unprotect`, which removes exact entries (FR-DEL-3's "a human first edits the deny list in config"). It is never read from project config, flags, or the environment.
- A project config file may not set `delete.mode = "hard"` or change `evaluate.triggers`. A cloned repository cannot weaken deletion or cause network calls. Such keys in a project file are `BROT203`, exit 2.
- A project config may not set `recognize.cloud` (as built, P04): a cloned repository may not add recognizers. Such a key is `BROT203`.
- `recognize.file-exclude-prefixes` concatenates across every layer, like `deny.prefixes` (as built, P04), so a project file cannot empty the user's list. Each entry must be an absolute path, `~` or `~/…`; anything else (`$HOME/x`, a relative path, `~other/x`) is `BROT203`, naming the entry.
- A project config **may** set `delete.mode` to `quarantine` or `trash`, per type. This is T4 C-3 (a project-level default mode), met by R5.1's mandatory project layer rather than by a requirement change.

As built (P03):
- `--config` / `BROT_CONFIG` names a file read in place of the user config, at the user layer; it must exist (`BROT104`).
- The project file is looked for only inside a repository: from cwd up to the nearest ancestor holding `.git` (a directory or a worktree's file). Outside a repository no project file is read.
- An unknown section or key is `BROT203`, naming the key and the file; a file that does not parse is `BROT202`. A project file may not set `delete.mode-by-type.<type> = "hard"` , `liveness.stale-after`, or `delete.quarantine-retention` either: a cloned repository could otherwise mark live sessions dead or shorten how long quarantined files are kept.
- Every key in the example parses and merges now; only `evaluate.triggers` is read by a command in P03. The `delete.*`, `deny.*`, and `recognize.*` keys take effect in later milestones.

```toml
# ~/.config/brot/brot_config.toml — every key with its default
[delete]
mode = "quarantine"                 # quarantine | trash | hard
quarantine-retention = "14d"
[delete.mode-by-type]               # e.g. directory = "trash"
[deny]
paths = []                          # added to the built-in list
prefixes = []
unprotect = []                      # user/system config only: exact paths removed from the list
[evaluate]
triggers = ["on-demand", "session-start"]
[recognize]
file-exclude-prefixes = []          # added to FR-OBJ-9a defaults
cloud = []                          # [{ pattern = ["gcloud","run","deploy"], type = "run.service" }]
[liveness]
stale-after = "6h"
```

---

## 14. Errors, exit codes, logging (R67, R58, R6.1, R7.8)

- **Catalog.** `ErrorCode` is a `#[non_exhaustive]` enum in core with `const fn as_str()` returning `BROT` plus three digits. It is append-only and pinned by a row test (R67). The hundreds digit equals the exit code for 1xx–5xx.
- **Exit codes:** `0`, `1`, `2`, `3`, `4`, `5`, `130`, `143` (R6.1); as built (P06 review), also `129` for SIGHUP.

| Code | Exit | Meaning |
|---|---|---|
| `BROT000` | 1 | Unexpected (crash record written) |
| `BROT101` | 1 | I/O failure during an effect |
| `BROT102` | 1 | Network or transport failure (`git fetch`/`push`, `gh`) |
| `BROT103` | 1 | External tool failed (`git`, `gh`, check command) |
| `BROT104` | 1 | Config unreadable, or migration backup failed |
| `BROT201` | 2 | Usage or parse error |
| `BROT202` | 2 | Config does not parse |
| `BROT203` | 2 | Config value invalid or not allowed at that layer |
| `BROT205` | 2 | Consent needed but prompting unavailable (`--no-input`, no TTY) |
| `BROT301` | 3 | Object, session, or blocker not found |
| `BROT401` | 4 | `gh` not authenticated |
| `BROT402` | 4 | Trust level not allowed for this action (check command, `--as-human`, `--force` without TTY, `object validate` or unpin from a `hook`/`unattributed` caller) |
| `BROT501` | 5 | Database schema newer than this binary |
| `BROT502` | 5 | Stored status was stale; corrected (only reported under `--dry-run`), clean refused (FR-OBJ-4c) |
| `BROT503` | 5 | Not cleanable: blockers, `needs_validation`, or `keep` (as built, P06: also a cloud object with no delete command, or one already `cleaned` or `gone`, for `object clean`); also `object mark-cleaned` finding the object still present (the check is recorded), a pin or unpin from a status that does not allow it (§2), and `object mark-cleaned` on a `keep` object (unpin it first) |
| `BROT504` | 5 | Type check refused (overridable) |
| `BROT505` | 5 | Deny list (never overridable) |
| `BROT506` | 5 | Sanity pass refused (overridable) |
| `BROT507` | 5 | Remote branch moved (lease failed) or restore target occupied |
| `BROT508` | 5 | Object is being cleaned, or its cleanability changed between check and claim (§9 stage 10a) |
| `BROT901` / `BROT902` | 130 / 143 | SIGINT / SIGTERM (`signal-hook`) |
| `BROT903` | 129 | SIGHUP (as built, P06 review F5: handled like SIGTERM) |

- **SIGHUP and `nohup` (P06 review round 2, N1).** brot installs its own SIGHUP handler, which replaces an inherited "ignore", so a `nohup` prefix no longer keeps it running through a hang-up: it stops in order and exits 129. `signal-hook` 0.4.6 offers no safe way to read the inherited disposition (its registry checks for `SIG_IGN` only internally, to chain handlers), so brot cannot tell; run it under `setsid` or a terminal multiplexer instead.
- **Signals.** A pending SIGINT, SIGTERM or (as built, P06 review) SIGHUP ends a blocked wait and aborts a write before it commits, so the transaction rolls back and the command exits 130 or 143 (`BROT901` / `BROT902`). Once a write has committed, or when the command otherwise succeeds, the signal is ignored and the normal exit status stands.
- **Envelope (R7.8).** Under a machine format, the error goes to stderr as `{"error":{"code":"BROT503","message":"…","hint":"run 'brot blocker list --mine'"}}`. stdout stays empty on error.
- **Crates (R67).** `thiserror` in core; `anyhow` only in the facade binary.
- **Logging (R58).** `tracing` 0.1.44 with `tracing-subscriber` 0.3.23 (`env-filter`), to stderr, on one `-v`/`-q`/`--debug` ladder. In `brot hook` mode, stderr output is suppressed (harnesses may surface it) and a plain append-only file writer to `hook.log` is installed instead. R58 leaves the file-sink slot to R59, which is not cited, so this is a recorded addition (§16).

---

## 15. Interface impacts on T4 (`smorinlabs/bitrot-sanitation-skill`)

T4 is owned by its own session and is not edited here. These are the points its design must take from this document:

| T4 item | Impact |
|---|---|
| DEP-01 session register | Covered by `brot hook <h> session-start` (payload) and the auto-create in §10.2. No separate command is needed. |
| DEP-02, DEP-08 | `--json`/`-o json` everywhere, the exit table in §14, and `brot --version -o json`. |
| DEP-03 hook entry point | `brot hook <harness> <event>`, with event names per §10.3. Plugin version: the hook process's plugin-root environment variable (`MUSE_PLUGIN_ROOT`, `CLAUDE_PLUGIN_ROOT`, `PLUGIN_ROOT`, in that order; amended in P04-T06, the payload carries none) is read to locate the manifest and stored in `hook_events.plugin_version`. The full contract for T4 is `docs/hook-contract.md`. |
| DEP-13 | `hook_events` table; `brot session view <id>` shows events received. |
| HC-07a / conflict C-1 (pre-tool pass-through) | **Compatible without a requirement change.** `brot hook <h> pre-tool` is accepted as an `ignored` event (§10.1). Shipping that hook declaration is T4's call. FR-HOOK-16 still holds, because `brot` installs nothing and acts on nothing pre-tool. |
| C-3 project-level default mode | **Met** through R5.1's project layer (§13). |
| C-2 stored cleanup policy, C-4 worktree archive and local-branch backup modes | **Not adopted.** They reopen D-3 and D-4, which this phase does not do. Partial seams already exist: local-branch backup refs (§6.2), and config layering a policy key could join. Reopening either is an owner decision for a later phase. |
| OpenCode env injection | Exact prefix format `BROT_SESSION=opencode:<sessionID> ` (§10.3). |
| OpenCode fork parent (P04) | The plugin should add a top-level `forkedFrom` (the parent session ID) to `session-forked`; without it the fork link is normally missing while OpenCode runs (§10.3). |
| Session-start background refresh (P04) | With `session-start` in `evaluate.triggers`, a session-start hook may leave a detached `brot blocker evaluate` child that calls `gh`; it stops at 120 s and exits by 125 s, one per session (§5). |
| OpenCode root session start (P04) | OpenCode does not deliver the root's `session.created` (D8), so the plugin sends a minimal `{"data":{"sessionID":…}}` as `session-created` itself; without it a root OpenCode session gets no session-start context and no refresh (§10.3). A repeat is harmless. |
| Command spellings | Use §12.2's canonical paths. |

---

## 16. Blueprint conformance and departures (NFR-4, pin `v0.2.0`)

| Decision | How `brot` follows it | Departure and reason |
|---|---|---|
| R02 workspace | Facade at root, `crates/core`, `crates/cli`; `tests/workspace_edges.rs`; `cargo-deny` bans | No `crates/web` (NFR-4 says "without the web package") |
| R01 ports (via R02/R32) | Dyn-compatible sync ports, shipped fakes, generic contract functions (§1.2, §3.6, §6.3) | — |
| R05 sync | No async anywhere; `rusqlite` is blocking; background work is a detached child process, not a thread pool | — |
| R60 `clap` derive | `clap` 4.6.6 (`derive`, `env`, `wrap_help`), `clap_complete` 4.6.9, in `crates/cli` only; `disable_version_flag` with a plain `-V/--version` global | `--version -o json` emits `{"version","commit","built"}` instead of R60's `{"version","target","rustc"}`, because T4 DEP-08 consumes this shape (§12.1). Bare `brot` prints help to stdout and exits 0 (R7.9); R60 leaves that open. |
| R67 errors | §14; `BROT` prefix in place of `RSLB` | Prefix only (a template placeholder). `BROT402` maps a non-auth *trust* refusal to exit 4, the "authorization required" class. |
| R57 XDG | `etcetera` 0.11.0, one `Dirs` value | Namespace segment `brot` |
| R58 tracing | stderr subscriber, one ladder | **Addition:** a hook-mode file sink, because FR-HOOK-8 requires a local failure log. R59 (file sink) is not cited by NFR-4. |
| R32 tests | `cargo-nextest` 0.9.146, `assert_cmd` 2.2.2, `predicates` 3.1.4, `mod slow` / `mod live` classes | — |
| R33 property/snapshot | `proptest` 1.11.0, `insta` 1.48.0 (help, JSON schemas, `sqlite_schema`, hook outputs) | — |
| R06 (not cited, binding as template policy) | `unsafe_code = "forbid"`; liveness and detaching use safe std APIs (§5, §10.4) | — |
| Not covered by the blueprint | `rusqlite` 0.41.1 + `rusqlite_migration` 2.7.0 (Q25.A); `trash` 5.3.0 (macOS); `shell-words`; `jiff`; `toml` | Exact versions for the last three are chosen at P01 and pinned in `Cargo.lock` |

---

## 17. Traceability (all 99 FR/NFR rows)

Milestones: **P01** scaffold · **P02** core registry · **P03** status, blockers, doctor · **P04** harness hooks · **P05** safe delete · **P06** cloud checks. Where two are listed, the first delivers the requirement and the second extends it.

| ID | Design § | Milestone |
|---|---|---|
| FR-OBJ-1 | §2, §6.2 | P02 |
| FR-OBJ-2 | §2, §6.1 | P02 |
| FR-OBJ-3 | §3.2 `notes`, §12 | P02 |
| FR-OBJ-4 | §2, §3.2 | P02 |
| FR-OBJ-4a | §3.5 | P02 |
| FR-OBJ-4b | §2, §8.1 | P02 |
| FR-OBJ-4c | §9 stage 2 | P05 |
| FR-OBJ-4d | §10.4 | P03 |
| FR-OBJ-5 | §3.2 `registrations` | P02 |
| FR-OBJ-5a | §3.4 | P02 |
| FR-OBJ-5b | §3.4, §12 `validate` | P02 |
| FR-OBJ-5c | §8.1, §12 | P03 |
| FR-OBJ-5d | §5, §10.1 | P04 |
| FR-OBJ-6 | §3.2 `object_links`, `blockers` | P02 |
| FR-OBJ-7 | §3.2, §6.2 | P02, P03 (evaluation) |
| FR-OBJ-7a | §3.2 `blockers` | P02 |
| FR-OBJ-7b | §12 `blocker resolve` | P02 |
| FR-OBJ-7c | §9 stage 3 | P05 |
| FR-OBJ-7d | §7, §12 | P03 |
| FR-OBJ-8 | §2, §3.2 `UNIQUE` | P02 |
| FR-OBJ-9 | §10.3 recognizers | P04 |
| FR-OBJ-9a | §10.3, §13 | P04 |
| FR-OBJ-10 | §3.2 `registrations` | P02 |
| FR-OBJ-11 | §3.2 `action_log` | P02 |
| FR-OBJ-12 | §11, §12 | P02, P06 (check command) |
| FR-OBJ-13 | §7 | P02 (D-7 base), P03 (D-21 walk) |
| FR-OBJ-13a | §7 | P02 |
| FR-SES-1 | §3.2 `sessions` | P02 |
| FR-SES-2 | §3.2 `transcript_path` | P02 |
| FR-SES-3 | §3.2 `session_links`, §10.3 | P02, P04 |
| FR-SES-4 | §10.4 | P03 |
| FR-SES-5 | §7 | P03 |
| FR-SES-6 | §3.1, §10.1 | P04 |
| FR-SES-7 | §10.4, §12 | P03 |
| FR-HOOK-1 | §10.1 | P04 |
| FR-HOOK-2 | §10.4 | P03 (checks), P04 (PID capture) |
| FR-HOOK-3 | §10.3 | P04 |
| FR-HOOK-4 | §10.3 | P04 |
| FR-HOOK-5 | §10.2 | P02 |
| FR-HOOK-5a | §8.3 | P04 |
| FR-HOOK-5b | §3.2 `meta.machine_id` | P02 |
| FR-HOOK-6 | §10.1 budgets | P04 |
| FR-HOOK-7 | §5, §10.1 | P04 |
| FR-HOOK-8 | §10.1 | P04 |
| FR-HOOK-9 | §8.3, §10.5 | P04 |
| FR-HOOK-10 | §10.1 fixtures | P04 |
| FR-HOOK-11 | §10.3 | P04 |
| FR-HOOK-12 | §10.3 | P04 |
| FR-HOOK-13 | §10.3 | P04 |
| FR-HOOK-14 | §10.3 (accepted gap; FYI at start) | P04 |
| FR-HOOK-15 | §10.4 (accepted gap; liveness) | P04 |
| FR-HOOK-16 | §10.1, §15 | P04 |
| FR-HOOK-17 | §10.5 | P04 |
| FR-HOOK-18 | §8.3 `--discover`, §10.1 | P03, P04 |
| FR-HOOK-19 | §10.3 | P04 |
| FR-STAT-1 | §8.1, §12 | P03 |
| FR-STAT-2 | §8.1 | P03 |
| FR-STAT-3 | §6.1 `discover`, §8.3 | P03 |
| FR-STAT-4 | §12.1 | P02 (every command as built) |
| FR-STAT-5 | §8.2 | P03 |
| FR-STAT-6 | §5, §8.2 | P04 |
| FR-STAT-7 | §7, §3.2 `last_fyi_at` | P04 |
| FR-STAT-8 | §8.2 | P03 |
| FR-STAT-9 | §8.3 | P03 |
| FR-STAT-10 | §8.3 | P03 |
| FR-DEL-1 | §9 stage 6 | P05 |
| FR-DEL-2 | §9 stage 6 | P05 |
| FR-DEL-3 | §9, §13 | P05 |
| FR-DEL-3a | §9, §13 | P05 |
| FR-DEL-4 | §6.2 | P05 |
| FR-DEL-5 | §9 stage 9, §6.3 C5 | P05 |
| FR-DEL-6 | §9 stage 1 | P05 |
| FR-DEL-7 | §6.2 remote branch | P05 |
| FR-DEL-8 | §9 stage 8 | P05 |
| FR-DEL-9 | §9 stage 7 | P05 |
| FR-DEL-10 | §9 modes, §13 | P05 |
| FR-DEL-11 | §9, §3.2 `quarantine_items`, §8.3 recovery | P05 |
| FR-DEL-12 | §9 `trash` | P05 |
| FR-DEL-13 | §9 `hard` | P05 |
| FR-DEL-14 | §9 `quarantine` | P05 |
| FR-CLOUD-1 | §2, §11 | P02 (record), P06 |
| FR-CLOUD-2 | §11 | P06 |
| FR-CLOUD-3 | §6.2, §11 | P06 |
| FR-CLOUD-4 | §11 | P06 |
| FR-CLOUD-5 | §11 | P06 |
| FR-CLOUD-6 | §11 | P06 |
| FR-CLOUD-7 | §11 | P06 |
| NFR-STO-1 | §3.1 | P02 |
| NFR-STO-2 | §3.1, §5 | P02 |
| NFR-STO-3 | §4 | P02 |
| NFR-STO-4 | §12 `db export/import` | P03 |
| NFR-STO-5 | §13 | P01 (`Dirs`), P02 |
| NFR-STO-6 | §3.2 (no automatic prune) | P02 |
| NFR-STO-7 | §12 `db prune`, §3.2 trigger | P03 |
| NFR-1 | §1.1 | P01 |
| NFR-1a | §0, §16 | P01 (`bundled` build check), P02 |
| NFR-2 | §1.2, §5 | P03, P05 (enforced by C2 and hook tests) |
| NFR-3 | §12, §13, §14, `CONFORMANCE.md` | P01 (global flags), every milestone |
| NFR-4 | §16 | P01 |

Row count check: 27 FR-OBJ + 7 FR-SES + 21 FR-HOOK + 10 FR-STAT + 15 FR-DEL + 7 FR-CLOUD + 7 NFR-STO + 5 NFR = 99. P01's automated verification runs a check that every `FR-`/`NFR-` ID in `docs/requirements.md` appears in this table.

---

## 18. Risks and verification owed

| # | Risk or unverified fact | Where it is closed |
|---|---|---|
| V1 | Hook p95 under 100 ms with a fresh process, SQLite open, and one `git rev-parse` | **Closed (P04-TS05)** on macOS arm64: debug-build p95 33.4 ms for `git worktree add -b`, 18.1 ms for a file in a 10,000-entry directory (§10.1). The Linux CI leg is not measured yet; the fallback (drop the `git rev-parse`, canonicalize lazily at `doctor`) stays available |
| V2 | Codex `/clear` event order and the same-PID fact (same-process rule) | P04, before enabling the rule for Codex |
| V3 | Claude Code `Write` response distinguishes create from edit | **Closed (P04-TS01):** `tool_response.type` is `create` or `update` (`tests/fixtures/hooks/claude-code/PostToolUse.write-{create,update}.json`). Muse and OpenCode do not report it; their writes are `unknown` and register nothing |
| V4 | Muse payload fields (FR-HOOK-10) | **Closed (P04-TS01)** for session, tool, failure, subagent, and resume events, captured from a real `muse exec` run: `muse plugins hook test` only replays a fixture (D1). Fork, `/clear`, and compaction are still uncaptured |
| V5 | `CODEX_THREAD_ID` and `MUSE_SESSION_ID` reach the agent shell | P04 `doctor` attribution check (built, P04-T05: per-harness verdict over 7 days, §8.3) + manual verification (owed) |
| V6 | `claude plugin list --json` exists for trust reporting | **Decided (P04-T05):** not used; `doctor` runs no harness command and reads Claude Code's plugin registry and `settings.json` instead (§10.5) |
| V7 | `rusqlite` 0.41.1 builds `bundled` on macOS arm64 and Linux x86_64 at MSRV 1.96 | P01 CI |
| V8 | The hook's parent (or grandparent, through a shell) is the harness process, for every harness. The same-process `continues` rule and PID liveness depend on it. | **Captured for Claude Code and Muse (P04-TS01, D11):** the direct parent is `claude` or `muse-bin-<version>`, with no shell between, for simple hook commands (`parent_chain` in the `.env.json` fixtures). Muse's binary name is versioned, so match the `muse-bin-` prefix. OpenCode runs no hook process (the plugin is in the server). Codex unknown. Fallback: `harness_pid` NULL, no same-process links, liveness from transcript and native lists only (§10.4); `doctor` reports it |
| V9 | Whether any harness gives its agent shell a TTY on stdin. D-14 trust (`human` vs `unattributed`) and the R8.1 prompt both depend on it. | P02 manual check in all four harnesses. If one does, attribution must come from its session variable (FR-HOOK-5), and the skill passes `--yes` |
