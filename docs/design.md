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
| `bitrot-sanitation` | repo root | The facade and composition root, holding `[[bin]] name = "brot"` and every **production adapter**: `SqliteStore`, `SystemFs`, `GitCli`, `GhCli`, `SystemProcess`, `MacTrash`, `SystemClock`. It is the only place adapters are constructed (R01 F002). | `core`, `cli`, adapter crates (`rusqlite`, `trash`, `rustix`, …) |
| `bitrot-sanitation-core` | `crates/core/` | The domain: models, ports (traits), services, the `ObjectType` trait and the built-in types, hook payload normalization and recognizers, the sanity pass, the scope rules, and the `ErrorCode`/`Exit` catalog. It holds the shipped fakes (`InMemoryStore`, `FakeFs`, `FakeGit`, …) and the contract-test functions. | `serde`, `serde_json` (hook payloads are JSON values), `thiserror`, `shell-words`, `jiff` only. This allow-list is enforced by R02's `tests/workspace_edges.rs` and the `cargo-deny` bans. |
| `bitrot-sanitation-cli` | `crates/cli/` | The front end: `clap` derive grammar, rendering (`table`, `json`, `jsonl`, `name`), TTY detection, confirmation prompts, exit mapping. | `core` only |

The core never names `rusqlite`, `clap`, or a process API. A built-in type that runs `git` does so through the `GitPort` trait. That split is what lets the D-20 contract suite (§6.3) and the store contract suite (§3.6) run against fakes and real adapters alike.

### 1.2 Ports (R01 pattern: dyn-compatible `Send + Sync` traits, no `async fn`)

| Port | Production adapter | Used for | Network? |
|---|---|---|---|
| `Store` | `SqliteStore` (facade) | All persistence (§3) | no |
| `FsPort` | `SystemFs` (uses `rustix` in the facade, so the core allow-list holds) | `lstat`/`fstatat`, `realpath`, `read_link`, walks relative to an open directory, exclusive rename (§9.5), remove, volume ID (`st_dev`) | no |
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
| `file`, `directory` | Absolute path, with the parent `realpath`-resolved and the final component not followed (so a symlink is registered as the link, not its target). As built (v0.2.1): an existing final component takes the spelling its parent directory stores when the typed name differs only by case and exactly one entry matches, so `F.TXT` and `f.txt` are one object on a case-insensitive volume. A missing component, an ambiguous match, or an unlistable parent keeps the typed name. Unicode normalization (NFC vs NFD) is not folded. | `file:/Users/s/tmp/out.csv` |
| `worktree` | `realpath` of the worktree root, plus the common git dir of its primary repo | `worktree:/Users/s/c/x-fix?repo=/Users/s/c/x/.git` |
| `branch` | Primary repo common dir + full ref; a remote branch adds the remote name and the remote URL. As built (v0.2.1): userinfo is stripped from a `scheme://` URL before it is stored; scp-style addresses and query strings are kept as git returns them. Existence of a remote branch is read from the local remote-tracking ref only (no network): present means exists, and the `BROT503` refusal from `object mark-cleaned` hints at `git fetch --prune <remote>`; absent means unknown | `branch:/Users/s/c/x/.git#refs/heads/fix` · `branch:/Users/s/c/x/.git#refs/heads/fix@origin=https://github.com/o/x.git` |
| `pr` | `https://<host>/<owner>/<repo>/pull/<n>`, lowercased host, no trailing parts | `pr:https://github.com/o/x/pull/12` |
| `cloud` | provider / account-or-project / region / resource type / resource ID (FR-CLOUD-1) | `cloud:gcp/my-proj/us-central1/run.service/api` |
| `custom` | subtype + caller-supplied exact string | `custom:fly-volume/vol_123` |

**Status (FR-OBJ-4).** One stored status, plus the `orphaned` and `needs_validation` flags. Transitions:

```
            register                       blockers all resolved
 (new) ─────────────► active ◄────────────────────────────────► blocked
                       │ ▲  │
         type checks   │ │  │ check fails / new blocker
         pass (doctor) ▼ │  │
                      ready │
                        │   │
                  clean │   │ clean
                        ▼   ▼
                      cleaning ──┬──► cleaned        (hard, trash, worktree/branch/PR effects)
                        │        └──► quarantined ──purge──► cleaned   (original path still absent)
                        │                  │          └────► active    (original path re-created)
                        │                  └──restore──► active
                        └──release (refusal, effect error, signal)──► prior status (active or ready)
 active/blocked/ready ──(found missing by doctor or clean)──► gone
 keep, cleaning, quarantined, cleaned ──(found missing)──► unchanged; reported only
 active/blocked/ready ──(object update --status keep, validate --keep)──► keep   (never cleanable until unpinned)
 keep ──(object update --status active; agent or human only)──► active/blocked
 cleaned/gone ──(registered again)──► active
```

**Existence never overrides intent.** Only `active`, `blocked` and `ready` objects become `gone` when they are found missing. A `keep` object found missing stays `keep` and is reported: `keep` wins over existence until a caller unpins it. A `quarantined` object's original path is absent by design. `cleaning` is left only through §9 stage 10 or `doctor --fix` claim recovery. `cleaned` is final until a new registration revives it. This rule binds every writer, including P03's `doctor` (§8.3).

`cleaning` is written by the step-10a claim transaction (§9), together with a `clean_claims` row that records the prior status (§3.2, migration 3), before any effect runs. It is left by step 10d (the final status), by the release path (the prior status, re-derived), or by `doctor --fix` recovery from the claim row (§8.3). `derive_status` keeps `cleaning` as it is, so no other writer can end a claim. While an object is `cleaning`, writes that could change its plan refuse with `BROT508` (§9.4). `status_checked_at` and `status_reason` are written with every status change (FR-OBJ-4b). As built (v0.2.1): `status_checked_at` moves only on a status change or an existence check (`object mark-cleaned`); notes, links, blocker adds and a plain `object validate` move `updated_at` only. Pinning is allowed only from `active`, `blocked` or `ready`, and unpinning only from `keep`; any other current status refuses with `BROT503`, and `cleaning` with `BROT508`. Unpinning makes an object cleanable again, so it needs an `agent` or `human` caller (`BROT402`); pinning is open to every caller.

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
  method TEXT NOT NULL CHECK (method IN ('rename','copy-verify-delete')),  -- P05 writes 'rename' only (§9.5, Q-A)
  state TEXT NOT NULL CHECK (state IN ('pending','held','abandoned','restored','purged')),
  created_at TEXT NOT NULL,         -- the step-10a claim; the row exists before the move (§9)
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

**Migration 3 (P05, not yet written).** P05 adds this forward-only step (§4) as `src/migrations/003_clean_claims.sql`. It adds no action name: the `action_log` `CHECK` list stays as it is, and the clean pipeline's outcomes (done, released, recovered) live in `detail` of the existing `clean`, `update` and `doctor-fix` actions.

```sql
CREATE TABLE clean_claims (         -- §9 step 10a; one row per object in `cleaning`
  object_id    INTEGER PRIMARY KEY REFERENCES objects(id),
  prior_status TEXT NOT NULL CHECK (prior_status IN ('active','ready')),  -- restored by a release
  prior_reason TEXT NOT NULL,
  session_id   INTEGER REFERENCES sessions(id),     -- the claiming session; NULL for human / unattributed
  mode         TEXT CHECK (mode IN ('quarantine','trash','hard')),  -- NULL for types without a delete mode
  backup_ref   TEXT,                -- the planned refs/brot/backup/<obj-id>/<n>, for git types (§6.2)
  created_at   TEXT NOT NULL
) STRICT;

-- One live quarantine row per object (§9 step 10a).
CREATE UNIQUE INDEX quarantine_items_one_live
  ON quarantine_items(object_id) WHERE state IN ('pending','held');
```

A claim row exists exactly while its object is `cleaning`: step 10a inserts it in the same transaction that writes `cleaning`, and step 10d, the release path and `doctor --fix` recovery delete it in the transaction that ends `cleaning`. `db prune` (P03) skips any object that has a `clean_claims` row or a `pending` or `held` quarantine row. If owner decision Q-A chooses option B (copy, verify, delete), this migration also gains a manifest digest column on `quarantine_items`; option A needs none.

### 3.3 Indexes

`registrations(object_id)`, `action_log(session_id, object_id)`, `action_log(object_id, ts)`, `blockers(object_id, state)`, `session_links(src, kind)`, `objects(status)`. Migration 3 adds the partial unique index `quarantine_items_one_live`.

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
- **Sequence.** Any command except `brot hook …`, a report-only `brot doctor` (FR-STAT-9 writes nothing) and `brot object clean --dry-run` (§9.3: reports `BROT501` and stops) runs this sequence when `pending_migrations(conn) > 0`:
  1. Take an exclusive advisory lock on `<data>/brot/migrate.lock` with `std::fs::File::lock` (safe std API, stable since Rust 1.89).
  2. Re-read `pending_migrations`. If it is now 0, another process migrated, so unlock and continue.
  3. Back up with `VACUUM INTO '<data>/brot/backups/brot-v<from>-<ts>-<pid>.db'`. SQLite documents that the output "is a consistent snapshot of the original database" and that the target must not already hold content. The PID in the name keeps names unique. `VACUUM` cannot run inside a transaction, which is why the backup comes before `to_latest`, under the file lock instead.
  4. Run `to_latest`, then unlock.

  The backup is taken whenever a step is pending, including on a fresh install, where it is an empty `brot-v0-…` file; that is what makes "backup exists before the step" testable with one migration.

  If the backup fails, the migration does not run, and `brot` exits 1 with `BROT104`. `brot doctor` without `--fix` reports "schema behind (v N → v M)"; `brot doctor --fix` migrates.
- **Hooks never migrate.** A migration plus backup cannot fit FR-HOOK-6/7. A hook that finds a pending migration, or cannot take the lock without waiting (`File::try_lock`), records nothing. It logs `schema-behind` and exits 0 (fail-open, FR-HOOK-8). The next session-start context tells the agent to run `brot doctor --fix`.
- **Newer file, older binary.** If `user_version` is ahead of the binary's list, every command refuses with `BROT501` (exit 5). The hook path fails open. Downgrades are never attempted.
- **Tests.** Each migration ships with a fixture database at the previous version, plus an `insta` snapshot of the resulting `sqlite_schema`. A race test starts two migrating processes and asserts that exactly one backup is written and both succeed.

---

## 5. Concurrency model (NFR-STO-2)

- **Short write transactions.** Every write uses `BEGIN IMMEDIATE`, which "causes the database connection to start a new write transaction immediately" (sqlite.org/lang_transaction.html). Lock contention therefore surfaces at `BEGIN`, where `busy_timeout` applies. A deferred transaction that reads first and then writes can instead fail mid-transaction. The same page says that when another connection "is already in the process of modifying the database, then upgrading to a write transaction is not possible and the write statement will fail with SQLITE_BUSY".
- **No network or process I/O inside a transaction.** Services gather facts first (git, `gh`, filesystem, check commands), then open a short transaction to record them. The status re-check inside `object clean` (§9) follows the same rule: evaluate, then write.
- **Hook budget.** A hook process sets `busy_timeout = 250` ms. If the lock is not obtained in time, the event goes to the fail-open log and the hook exits 0 (FR-HOOK-8). A contended write lost from a hook is acceptable, because hooks are an aid (FR-OBJ-5d) and `doctor --discover` reconciles (FR-STAT-3).
- **Background evaluation (FR-STAT-6).** The session-start hook first writes the cached FYI. It then spawns `brot blocker evaluate --session <id> --trigger session-start` detached, using `std::process::Command` with `process_group(0)` (a safe Unix API, so it complies with R06 `unsafe_code = "forbid"`) and null stdio. The child is an ordinary short-transaction writer.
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

| Type | `check` (FR-DEL-4; refusal keys in §9.2) | `evaluate` conditions | `plan_clean` effects |
|---|---|---|---|
| `file`, `directory` | Sanity pass only (§9 stage 6) | `path-absent` | `Quarantine` / `Trash` / `Unlink` of the root, per mode (FR-DEL-10–13, §9.5) |
| `worktree` | In order, each a refusal key: HEAD has a commit (`git rev-parse --verify --quiet HEAD`; else `unborn-head`); not locked (`git worktree list --porcelain`; else `locked`); `git status --porcelain=v2 --untracked-files=all --ignore-submodules=none` is empty (else `dirty-tree`; the explicit flags override a user's `status.showUntrackedFiles=no`); no `skip-worktree` or `assume-unchanged` entry (`git ls-files -v` shows no `S` and no lowercase tag; else `hidden-changes`); no initialized submodule (a mode-`160000` entry in `git ls-files --stage` whose path holds a `.git`; else `submodules`); no ignored entry outside `delete.worktree-disposable` (`git status --porcelain=v2 --ignored=matching --untracked-files=all`; else `ignored-files`, **Pending owner decision Q-B**); every commit on HEAD is on some remote-tracking ref (`git rev-list HEAD --not --remotes` is empty; else `unpushed-commits`) | `path-absent` | `GitBackupRef` (HEAD, below), then `GitWorktreeRemove`: `git -c status.showUntrackedFiles=all worktree remove <path>`, so git itself refuses a file created after the check. `--force` (once) is added only when the override gate cleared `dirty-tree` or `submodules` (§9.2). No `git worktree prune`: it acts on every worktree in the repository, and `remove` already deletes the target's administrative entry (FR-DEL-6). |
| `branch` (local) | Not checked out in any worktree (`git worktree list --porcelain`; else `checked-out`); at the recorded SHA, merged into its base (`git merge-base --is-ancestor <sha> <base>`) or on a remote (`git branch -r --contains <sha>`), else `unmerged` | `branch-merged` | `GitBranchDeleteLocal`: one ref transaction through `git update-ref --stdin` (below) that creates the backup ref and deletes `refs/heads/<name>` only if it still points at `<sha>`. Then `git config --remove-section branch.<name>`, best effort: a failure is recorded in the `clean` action's `detail` and is not an error. No `git branch -d`: it checks the configured upstream or HEAD instead of brot's predicate, and deletes without comparing the ref's old value. |
| `branch` (remote) | Local only (no network, C5): the remote has exactly one push URL (`git remote get-url --push --all <remote>`), and that URL and the fetch URL (`git remote get-url <remote>`), with userinfo stripped as §2 stores it, both equal the recorded URL; else `remote-url` | `branch-merged` | `GitFetchPinned`, `GitBackupRef`, `GitPushDeleteLeased` (FR-DEL-7 command verbatim), below. The plan's lease target is the tracking ref's SHA when one exists, otherwise "fetched at execution" |
| `pr` | None (closing is reversible) | `pr-merged-or-closed` | Stage 5 reads the state (`gh pr view <url> --json state`). Open: `GhPrClose` (`gh pr close <url>`). Merged or closed: `MarkOnly` |
| `cloud` | None | `cloud-gone` (runs the check command, if one is registered) | `PrintCommand` only (FR-CLOUD-3). Printing proves nothing was deleted, so brot takes no claim and writes no status: the object keeps its status until `object mark-cleaned` (P06). The final status after such a plan is never `cleaned` |
| `custom` | `no-check` unless a check command exists: needs a human `--force` or `--force-agent` with `--override BROT504:no-check` | — | `MarkOnly` (a recorded clean) |
| any | — | `object-cleaned` (evaluated by core from the store, not by a type) | — |

**Backup refs** (FR-DEL-7, design addition for worktrees and local branches). Every branch or worktree HEAD that a clean removes is first pinned under `refs/brot/backup/<obj-id>/<n>` in the primary repository. `<n>` is 1 plus the highest `<n>` already under `refs/brot/backup/<obj-id>/` (`git for-each-ref`, read in stage 5). It is recorded in the `clean_claims` row in step 10a, so recovery knows which ref the attempt made. The ref is created only if absent: the `create` command of `git update-ref --stdin` fails when the ref exists, and that refuses with `BROT509` and releases. The ref name and its SHA go into the `clean` action's `detail`. brot never moves or deletes a backup ref in v1, so a second clean of a re-registered object never overwrites the first one's history. FR-DEL-7 names the ref `refs/brot/backup/<object-id>`; the per-attempt suffix is a departure (§9.7). brot never writes the bare FR-DEL-7 name, which would also collide with the `<obj-id>/` directory of refs.

**Ref transactions.** `GitBackupRef` and `GitBranchDeleteLocal` send one transaction on stdin to `git update-ref --stdin`:

```
start
create refs/brot/backup/<obj-id>/<n> <sha>
delete refs/heads/<name> <sha>          # GitBranchDeleteLocal only: refused if the branch moved
prepare
commit
```

For a worktree, `<sha>` is the HEAD checked in stage 4 and re-checked in step 10b, and the transaction runs in the worktree with `verify HEAD <sha>` before `create`. A moved branch or HEAD fails the transaction, which creates nothing and releases with `BROT509`.

**Remote-branch effects.**
1. `GitFetchPinned` fetches the one ref and nothing else, with pruning and tag fetching off whatever the user's config says:
   `git -c fetch.prune=false -c fetch.pruneTags=false -c remote.<remote>.prune=false -c remote.<remote>.pruneTags=false fetch --no-tags <remote> +refs/heads/<name>:refs/remotes/<remote>/<name>`.
   - The fetched SHA differs from the planned lease target: `BROT507`, release, report the new head.
   - The remote ref does not exist (git reports "couldn't find remote ref"): the branch is already deleted on the server. If a tracking ref exists, one `git update-ref --stdin` transaction creates the backup ref at its SHA and deletes `refs/remotes/<remote>/<name>` at that SHA. The clean then finishes as `cleaned`, with `detail` `already-absent`; with no tracking ref there is nothing local to keep, and `detail` says so.
   - Any other fetch failure: `BROT102`, release.
2. `GitBackupRef` at the fetched SHA.
3. `GitPushDeleteLeased`: `git push --delete --force-with-lease=refs/heads/<name>:<sha> <remote> <name>`. A refused lease is `BROT507`, release, report the new head. On success git also deletes the local tracking ref.

The remote is addressed by its name, never by the stored URL, because the stored URL has its userinfo stripped (§2). The one-push-URL rule above is what pins the name to the recorded repository; step 10b re-runs it, so a `git remote set-url` after planning refuses.

**`GitCli` rules** (every call, every type):
- It passes an argument vector with `-C <repo>`, never a shell.
- It removes the repository-selection variables `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_COMMON_DIR`, `GIT_OBJECT_DIRECTORY` and `GIT_NAMESPACE` from the child's environment.
- It sets `GIT_TERMINAL_PROMPT=0`, so git never waits for credentials, and `LC_ALL=C`, so messages that brot matches ("couldn't find remote ref") are stable. Read-only calls also set `GIT_OPTIONAL_LOCKS=0` (the `--no-optional-locks` global option), so `git status` never rewrites the index.
- Network calls (`fetch`, `push`) and every `gh` call are killed after 120 s, which is `BROT102`.
- A call passes only on exit status 0 **and** the expected output. A non-zero exit is `BROT103`, never a pass: `git rev-list HEAD` on an unborn HEAD exits 128 with empty stdout.

**Recoverability.** A worktree is recoverable through its check (a clean tree and commits on a remote-tracking ref) and its HEAD backup ref. The check reads local tracking refs only, so a stale `origin/topic` can pass it; the backup ref is the guarantee, not the check (§9.6). **Ignored files** are listed in the plan (`git status --porcelain=v2 --ignored`). With working default option A of **Pending owner decision Q-B**, an ignored entry refuses (`BROT504:ignored-files`, overridable) unless some component of its path relative to the worktree root matches `delete.worktree-disposable` (default `["target/", "node_modules/", ".venv/", "build/", "dist/", "__pycache__/", ".DS_Store"]`; a trailing `/` matches directories only). File and directory modes (quarantine, trash, hard) apply only to `file` and `directory`, as D-4 scopes them. T4 conflict C-4 asks for an archive mode (§15).

### 6.3 Contract test suite

`pub fn assert_object_type_contract<T: ObjectType>(label: &str, make: impl Fn() -> T, fixtures: &TypeFixtures)` lives in core and is called once per built-in type from `crates/core/tests/object_types.rs`. It runs against recording fakes (`FakeFs`, `FakeGit`, `FakeForge`, `FakeCommand`). Each fake logs every call and panics on any call not in the test's allow-list.

| # | Property every implementation must hold |
|---|---|
| C1 | `canonicalize` is deterministic and idempotent: `canonicalize(canonicalize(x)) == canonicalize(x)`. Property-tested (`proptest`) over generated paths and URLs. |
| C2 | `canonicalize` and `locate` make no network call (the fake forge and `git fetch`/`push` panic). This supports FR-HOOK-7. |
| C3 | `evaluate` never returns `Err`. A port failure becomes `Unknown`, and `Unknown` never satisfies a blocker. |
| C4 | Every path an `execute` removes or moves away is inside `plan.roots`. Every path it creates is in `plan.destinations` (the quarantine item path and its `<n>.purging` sibling, §9.5). The only other paths it may change are the git administrative files that a listed git effect edits, which the plan names in `plan.git_admin`: `<common-dir>/worktrees/<name>/` for `git worktree remove`, the refs named in the plan, and the `branch.<name>` config section. Every effect executed is in `plan.effects`, in order. The recording fakes check all four. |
| C5 | `plan_clean` is pure with respect to mutation: running it twice yields equal plans, records no mutating fake call, and makes only read-only git calls with `GIT_OPTIONAL_LOCKS=0`. `--dry-run` prints exactly that plan (FR-DEL-5). |
| C6 | `check` returning `Refuse` stops `object clean` unless an override names that refusal's key and the key is overridable (§9.2); the deny list stops it even then. This is asserted through the core clean service with each type plugged in. |
| C7 | After a successful `execute`, the type's postcondition holds. `file`, `directory`, `worktree`, local `branch`: `locate` returns `Gone`. Remote `branch`: the push or the fetch reported the remote ref absent, and the local tracking ref is absent (so `locate` returns `Unknown`, as §2 defines). `pr`: its state is closed or merged; `locate` still reports that it exists. `cloud`, `custom`: unchanged (`Unknown`). |
| C8 | A type that declares a condition in `conditions()` evaluates it, and never evaluates one it did not declare. |
| C9 | `check` and `execute` agree. On an unchanged fixture where `check` passes, `execute` succeeds. For every overridable refusal key, `execute` with the effect variant that key selects (§9.2) succeeds. Fixtures include a submodule, a locked worktree, a branch pushed without an upstream, and a remote branch already deleted on the server. |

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

---

## 8. Status, blockers, and `doctor` (FR-STAT)

### 8.1 Reads never evaluate

`object list` (the old `status`) and `object list --status blocked` (the old `blocked`) read stored rows only (FR-STAT-5). Every row shows its freshness: `blocked · as of 09:14`.

### 8.2 Evaluation triggers (FR-STAT-5, 6)

The configuration key is `evaluate.triggers`, an array that defaults to `["on-demand", "session-start"]`. Recognized values are `on-demand`, `session-start`, and the reserved `scheduled`. `scheduled` parses and is rejected with "not available in v1", so OOS-6 fits the same configuration.

`brot blocker evaluate` evaluates every open `checked` blocker in scope through the owning type's `evaluate`. It writes `last_result`, `last_evaluated_at`, and the state change, plus a `blocker-evaluate` action when the state changes (FR-STAT-8).

### 8.3 `doctor` (FR-STAT-3, 9, 10; FR-HOOK-5a, 9; NFR-STO-3)

1. **Compute in memory.** For each object in scope: re-evaluate blockers, check session liveness (§10.4), run `locate`, and call `derive_status`. Existence reconciliation follows §2: only `active`, `blocked` and `ready` objects become `gone`; a missing `keep`, `quarantined`, `cleaning` or `cleaned` object is reported and never changed to `gone`. A remote branch whose local clone is gone is `unknown`, not `gone`: its existence is on the remote.
2. **Report.** For each object: stored status, computed status, what changed and why, and whether a fix is recommended.
3. **Write only with `--fix`.** A report-only run appends exactly one `doctor` action and writes nothing else (FR-STAT-9). It never migrates: a schema-behind database is reported, and `--fix` migrates (§4).
4. **Sections beyond objects:**
   - attribution per harness, which checks whether recent agent-shell registrations arrived `unattributed` (FR-HOOK-5a, T4 DG-06);
   - hooks per harness: installed, trusted or approved, and last event seen, from `hook_events` and harness config (FR-HOOK-9; how trust is read per harness is in §10.5);
   - objects in `cleaning`, and quarantine rows in `held`, recovered by the rules below.
   - `--discover` candidates (FR-STAT-3);
   - the database on a network filesystem (§3.1).
5. **Network warning.** `--all` prints "evaluating N checked blockers; this makes network calls" before running (FR-STAT-10).

**Claim recovery (`doctor --fix`).** Recovery never guesses and never acts on a live operation.
- **Lock first.** For each object, `doctor --fix` takes the object's lock (`<data>/brot/locks/obj_<id>.lock`, §9 step 10a) with `File::try_lock`. If another process holds it, a clean, restore or purge is running: report it and change nothing.
- **From the claim row.** A `cleaning` object is recovered from its `clean_claims` row (§3.2). "Release" below is §9's release path: the claim's prior status, re-derived, the claim row deleted. "Finish" writes the final status, appends a `clean` action with `detail` `{"outcome":"recovered"}`, and deletes the claim row. Every recovery also appends one `doctor-fix` action. A `cleaning` object with no claim row cannot be produced by migration 3's writers; it is reported and never changed.
- **Absent means absent.** A path counts as absent only when its containing directory exists: the original path's parent, and the item's `<obj-id>/` directory or the quarantine area above it. When a containing directory is missing (an unmounted volume, a moved tree), the evidence is unavailable: `doctor --fix` reports the object and changes nothing, and recovers it on a later run once the volume is back.
- **Every other branch ends the claim.** With the evidence available, no rule leaves an object in `cleaning`.
- **No claim row.** A `cleaning` object without a `clean_claims` row cannot come from migration 3's writers; it means an outside edit, or step 10d found its rows missing (`BROT508`). `--fix` ends it as `active` with `needs_validation` set and the reason `cleaning without a claim row`, so no clean can run until an `agent` or `human` caller validates it (stage 3, FR-OBJ-5b).

| Claim | Evidence (local only) | `--fix` |
|---|---|---|
| `quarantine` or `hard`, `pending` row | `<n>.purging` present (a `hard` deletion was interrupted by a crash) | finish the deletion as `quarantine purge` does (§9.5); row `purged`; finish as `cleaned`. If the deletion fails again, finish as `quarantined` with the row `held` over the `<n>.purging` remainder, as step 10c does |
| | original present, item path absent | the capture never happened: row `abandoned`; release |
| | original absent, item path present | the capture completed: row `held` with `moved_at`; finish as `quarantined`. For `hard`, the report says the deletion did not start and the item is kept |
| | both present | the capture completed and the original path was re-created afterwards (the capture is one atomic rename): row `held`; finish as `quarantined`; report the re-created path. Purge later decides its status (§9.5) |
| | both absent, mode `hard` | the deletion completed: row `purged`; finish as `cleaned` |
| | both absent, mode `quarantine` | the item vanished outside brot: row `abandoned`; release; the next existence check makes it `gone`. Reported prominently |
| `trash` | `locate` returns `Gone` | finish as `cleaned` |
| | otherwise | release |
| `worktree` | `locate` returns `Gone` (directory and administrative entry both absent) | finish as `cleaned` |
| | otherwise | release; report "`git worktree remove` was interrupted; inspect <path>". HEAD stays pinned by the backup ref when the claim's `backup_ref` exists |
| local `branch` | the claim's `backup_ref` exists and `refs/heads/<name>` is absent | the ref transaction committed: finish as `cleaned` |
| | otherwise | the transaction did not commit (it is atomic): release |
| remote `branch` | the claim's `backup_ref` exists and the tracking ref is absent | the push succeeded (git deletes the tracking ref on success) or the branch was already absent: finish as `cleaned` |
| | the tracking ref is present, or no backup ref exists | release; the next clean fetches again and handles an already-deleted branch (§6.2) |
| `pr`, `custom` | — | release; the next clean reads the PR state and only marks a closed PR |

**`held` rows outside a claim** (an interrupted `object restore` or `quarantine purge`; the lock rule applies):

| Evidence | `--fix` |
|---|---|
| `<n>.purging` present | finish the purge (§9.5): row `purged`, status from `locate` on the original path, `purge` action. If the deletion fails again, the row stays `held` and is reported; `quarantine purge` retries it |
| item path present | a normal quarantined item: no change |
| item path absent, original present, no `<n>.purging` | the restore's exclusive rename completed: row `restored` with `closed_at`, object `active` re-derived, `restore` action |
| item path absent, original absent, no `<n>.purging`, both containing directories present | the item is missing: nothing is left to protect. Row `purged`, object `cleaned`; the `doctor-fix` action's `detail` records `{"missing":true}`. Reported prominently |
| a containing directory missing | evidence unavailable: reported, never changed |
| `quarantine_path` outside `<data>/brot/quarantine/` and the original parent's `.brot-quarantine/` | reported (`BROT509`), never changed |

---

## 9. Safe deletion pipeline (FR-DEL)

```
brot object clean <id>… [--mode quarantine|trash|hard] [--dry-run]
                        [--force | --force-agent] [--override <key>]… [--reason <text>]
                        [--yes] [--fail-fast]
```

Each object goes through every stage on its own. With one ID, the command exits with that object's code from the table below. With several, it continues past a failed object and exits 1 if any failed (R6.3); `--fail-fast` stops at the first failure and exits with that object's code. Revised 2026-11-14 after the first P05-T00 review round; the record and the finding-by-finding map are in `docs/reviews/2026-11-14-s9-*.md`.

**Identifiers.** `<obj-id>` in paths and ref names is the object's rowid without the `obj_` prefix: for `obj_9`, `refs/brot/backup/9/1` and `<data>/brot/locks/obj_9.lock`.

**Numbering.** Stages are numbered 1–10. A step inside a stage is the stage number plus a letter (`6d`, `10c`). Every reference in this document uses that form.

**Release.** Several stages below end with "release". Release is one path, defined under stage 10, that ends a claim without cleaning.

### 9.1 Stages

| # | Stage | May write | Fails with |
|---|---|---|---|
| 1 | **Resolve.** The ID must be a registered object (FR-DEL-6). Its stored status must be `active`, `blocked` or `ready`; §9.4 gives the refusal for every other status. | nothing | Not registered: `BROT301`, exit 3. `cleaning`: `BROT508`, exit 5. `keep`, `quarantined`, `cleaned`, `gone`: `BROT503`, exit 5 |
| 2 | **Fresh status (FR-OBJ-4c),** steps 2a–2g below. If the derived status differs from the stored one, write the correction and refuse. | the correction (2g), and blocker state changes; nothing under `--dry-run` | Locator form changed: `BROT509`, exit 5. Stale or unconfirmable status: `BROT502`, exit 5 |
| 3 | **Cleanable?** No unresolved blocker (FR-OBJ-7c), not `needs_validation` (FR-OBJ-5b), not `keep`. | nothing | `BROT503`, exit 5 |
| 4 | **Type check** (FR-DEL-4). Acts on the `ObjectType::check` result computed once in step 2e. Each refusal carries a refusal key (§9.2). An overridable refusal does not stop the run here: it is collected and decided in stage 7. | nothing | A non-overridable key: `BROT504`, exit 5, at once, listing every key found |
| 5 | **Plan.** `plan_clean` produces the effects, the roots, the destinations brot will create, the git administrative paths an effect edits, the backup ref name, and the lease target (§6.2). | nothing | The underlying code, exit 1: `BROT101` (I/O), `BROT102` (network, PR state only), `BROT103` (external tool) |
| 6 | **Sanity pass** (FR-DEL-1–3a), steps 6a–6e below. | nothing | Deny list, mount point, linked worktree in a path plan, brot-owned path: `BROT505`, exit 5 (never overridable). Escaping symlink: `BROT506` (overridable), collected for stage 7 like a stage-4 refusal. Registered object inside the set: `BROT503`, exit 5; one in `cleaning`: `BROT508`, exit 5 |
| 7 | **Override gate (FR-DEL-9),** §9.2. Clears each collected refusal whose key an `--override` names; stops on the rest. | nothing (the override is persisted in step 10a) | An uncleared collected refusal: its code (`BROT504` or `BROT506`), exit 5, listing every uncleared key. `--force` without a TTY or from a non-human caller: `BROT402`, exit 4. Bad flag combination: `BROT201`, exit 2. Human reason not given: `BROT205`, exit 2 |
| 8 | **Dry run** stops here (FR-DEL-5, R8.6) and prints the plan, the full path set, every collected refusal with its key, and which given `--override` keys clear which refusal. Under `--dry-run`, stage 7 does not stop on an uncleared refusal; stage 8 reports it. It never prompts. Read-only rules for the whole run are in §9.3. | nothing | Schema behind the binary: `BROT501`, exit 5. An uncleared collected refusal: its code, exit 5. A plan that would proceed exits 0 |
| 9 | **Confirm (R8.1).** When stdin is a TTY, a stderr prompt lists the plan; `--yes` skips it. With no TTY there is no prompt (FR-DEL-8, D-3). If a harness gives an agent shell a TTY (V9), the T4 skill passes `--yes`, which supplies consent and overrides nothing. | nothing | `--no-input` without `--yes`, a declined prompt, or an empty answer: `BROT205`, exit 2 |
| 10 | **Lock, claim, verify, execute, finish,** steps 10a–10e below. | the claim (10a), the result (10d), or a release | Lock held or claim refused: `BROT508`, exit 5. Anything changed since stage 6: `BROT509`, exit 5. Effect: its own code (step 10c) |

`depends_on` links (FR-OBJ-6) are informational and no stage consults them. To make one object wait for another, add an `object-cleaned` blocker.

**Network (NFR-2).** Only these steps may use the network: blocker evaluation in step 2c (`gh` for `pr-merged-or-closed`), the PR state read in stage 5 (`gh pr view`), and the effects in step 10c (`git fetch`, `git push --delete`, `gh pr close`). Every other step, and `canonicalize` and `locate` everywhere (C2), is local.

**Stage 2 steps.**
- **2a. Locator form.** Re-run `canonicalize` on the stored locator. A different `locator_key` (for example, a parent directory replaced by a symlink) refuses with `BROT509` and writes nothing.
- **2b. Existence.** Run `locate`. `Gone` gives the fresh status `gone`. For `file`, `directory` and `worktree`, a missing *parent* directory (an unmounted volume, a moved tree) reads as unknown: the clean refuses with `BROT502` and writes nothing, so an unavailable volume never turns objects `gone`.
- **2c. Blockers.** Re-evaluate every `checked` blocker that is `open` or `satisfied`, through the owning type's `evaluate`. A `satisfied` blocker that now evaluates false reopens (state `open`). `resolved` blockers (marked by `blocker resolve`) are not re-evaluated. Under `--dry-run`, a blocker whose evaluation would run a `CommandPort` check command is not evaluated and prints as `not evaluated`.
- **2d. Validation.** Recompute `needs_validation` (§3.4).
- **2e. Type check.** Run `ObjectType::check` once; stage 4 acts on this result. The correction is one-directional: a stored `ready` whose check now refuses has the fresh status `active` (FR-OBJ-4c). A passing check never moves `active` to `ready` here; that is `doctor`'s job (§8.3). So a first clean of an `active` object with passing checks is not refused at stage 2.
- **2f. Liveness.** Check the liveness of the object's sessions (§10.4) and show `orphaned` in the plan. It does not affect cleanability; only `doctor --fix` writes the flag.
- **2g. Compare.** Call `derive_status` with these facts. If the status differs from the stored one, write in one `BEGIN IMMEDIATE` transaction: the new status and reason, the blocker state changes (each with a `blocker-evaluate` action, FR-STAT-8), and an `update` action with `detail` `{"source":"clean-stage-2","from":…,"to":…}`; then refuse with `BROT502`. If only blocker states changed, they are written in their own short transaction and the pipeline continues. Under `--dry-run` all of this is reported, not written.

**Stage 6 steps, the sanity pass** (FR-DEL-1–3a). It works over every root of the plan. The deny list applies to *deletion sources*: the paths an effect removes or moves away. The destinations brot creates (the quarantine item path) are brot-owned creations, not deletion sources.
- **6a. Expand and capture.** Open each root's parent directory and record the root's identity `(st_dev, st_ino, file type)` from `fstatat` without following symlinks, and the parent's identity too. Walk the root without following symlinks (`openat` with `O_NOFOLLOW`, relative to the open parent) and record a manifest: every entry's relative path, type, size, mtime, ctime and inode, plus each symlink's target text. This path set is the "full resolved set" that `--dry-run` prints.
- **6b. Symlinks.** Resolve every symlink's target. A target outside the root's tree is flagged; a recursive delete containing a flagged link refuses with `BROT506` (key `BROT506:escaping-symlink`).
- **6c. Mount points.** A root whose `st_dev` differs from its parent's, or any entry whose `st_dev` differs from the root's, refuses with `BROT505`. The walk never descends across a mount. This is a deny-list-class refusal: no override clears it.
- **6d. Deny list.** Every deletion source is matched, as walked and as its `realpath`, against both forms of every entry. Each entry is canonicalized with the `file` locator function (§2), and both the written form (after `~` and `$HOME` expansion) and the canonical form are kept, so `/etc` also matches `/private/etc` on macOS. A source matches an exact entry when it equals it, and a prefix entry when it equals it or lies under it. The effective list:
   - exact entries: `/`, `$HOME`;
   - every primary repository root in the set (a directory whose `.git` is a directory), and every path inside a primary repository's git directory;
   - every linked-worktree root (a directory whose `.git` is a file) in a `file` or `directory` plan, and a `file`/`directory` object that is itself a linked worktree: a linked worktree is cleaned only as a `worktree` object, through its type check (FR-DEL-3a, FR-DEL-4);
   - the default prefixes of FR-DEL-3a, plus every `deny.prefixes` entry;
   - `brot`'s data dir (`$XDG_DATA_HOME/brot/`), the resolved database path (`BROT_DB` or the default) with its `-wal` and `-shm` files, and the backups directory;
   - the config files: `$XDG_CONFIG_HOME/brot/`, each `$XDG_CONFIG_DIRS/brot/brot_config.toml`, the `BROT_CONFIG` file when set, and every project `.brot/` directory;
   - every `.brot-quarantine/` directory (§9.5; **Pending owner decision Q-A**);
   - every `deny.paths` entry.

   Inside the data dir and `.brot-quarantine/` directories, only `object restore` and `quarantine purge` may remove entries that the database records as `held` (FR-DEL-3a), plus `hard` mode removing the item it has just captured (§9.5, §9.7); for that removal the deletion source the deny list checked is the original root. That is a rule of the list, not an override. No flag or environment variable overrides the deny list (FR-DEL-3, D-15). The effective list is the built-in list, plus every `deny.paths`/`deny.prefixes` entry from every layer, minus the exact entries named in `deny.unprotect` in the **user or system** config file. A project config can only add (§13). `deny.unprotect` takes exact paths only, never a prefix or a pattern. Unprotecting a cloned repo root is therefore a deliberate one-path edit, for example `unprotect = ["/Users/s/c/old-clone"]`. `brot` never writes config, so an agent can make that edit only by writing the file outside `brot`, which D-5 already accepts as possible.
- **6e. Registered objects inside the set.** Load every other registered object whose locator path equals or lies under a root, including `worktree` and `branch` objects whose repository lies under a root. If any of them is not `cleaned` or `gone`, refuse with `BROT503` and name them: clean the children first (FR-OBJ-7c, §2 `keep`). If one of them is `cleaning`, refuse with `BROT508`. No override clears either refusal.

**Stage 10 steps.**
- **10a. Lock and claim.** Take an exclusive advisory lock on `<data>/brot/locks/obj_<id>.lock` with `File::try_lock` (the safe std API already used for `migrate.lock`, §4). If another process holds it, refuse with `BROT508`. Then, in one `BEGIN IMMEDIATE` transaction:
  1. Re-read the facts that stage 3 and step 6e approved: stored status, unresolved blockers, `needs_validation`, `keep`, and the statuses of the registered objects under the roots. Refuse with `BROT508` if any changed.
  2. Refuse with `BROT508` if another `cleaning` object's locator path equals, contains, or lies under any root of this plan. This reserves overlapping resources atomically.
  3. Write the status `cleaning`; a `clean_claims` row (§3.2, migration 3) with the prior status and reason, the calling session, the mode, the planned backup ref, and the time; any `override` action (§9.2); and, for `quarantine` and `hard`, a `quarantine_items` row in state `pending` with the original path, the planned item path and method `rename`. The partial unique index `quarantine_items_one_live` refuses a second live row for the object (`BROT508`).
- **10b. Verify.** Re-run the stage-4 `check` (for a remote branch this repeats the push-URL rule, so a `git remote set-url` after planning is caught), re-walk every root, and compare the full path set and every manifest field from step 6a, directories included. A check result with a refusal key that stage 7 did not clear, or any difference in the walk (a new, missing, replaced or modified entry), refuses with `BROT509` and releases.
- **10c. Execute.** Run the plan's effects in order (C4). Each effect has a point of no return; before it, any failure releases; after it, the clean finishes in step 10d. Effect failures keep their domain codes: `BROT101` (I/O), `BROT102` (network), `BROT103` (external tool, including a `git` non-zero exit), `BROT401` (`gh` not authenticated), `BROT507` (lease refused), all exit 1 except `BROT401` (exit 4) and `BROT507` (exit 5).

  | Effect | Point of no return | Before it | After it |
  |---|---|---|---|
  | `Quarantine` (§9.5) | the capture rename succeeds and the identity and manifest match | release; the `pending` row becomes `abandoned` | 10d: row `held`, object `quarantined` |
  | `Unlink` (`hard`, §9.5) | the captured item is renamed to `<n>.purging` | as `Quarantine`, except that a capture that verified but could not be renamed to `.purging` ends in 10d as `held` + `quarantined` (nothing deleted) | the deletion runs, then 10d: row `purged`, object `cleaned`. On an error or a signal mid-deletion, brot stops deleting and step 10d ends the claim as `quarantined` with the row `held` over the `<n>.purging` remainder; the command exits with the error's code (or 130 / 143). `quarantine purge` retries the remainder; `object restore` refuses a partial item (`BROT509`). Only a crash leaves the claim for `doctor --fix` (§8.3) |
  | `Trash` | `trash::delete` returns success | release | 10d: `cleaned` |
  | `GitWorktreeRemove` | `git worktree remove` exits 0 | release (the HEAD backup ref stays; it is immutable and harmless) | 10d: `cleaned` |
  | `GitBranchDeleteLocal` | the `git update-ref --stdin` transaction commits | release | 10d: `cleaned` |
  | `GitPushDeleteLeased` | `git push --delete` exits 0 | release | 10d: `cleaned` |
  | `GhPrClose` | `gh pr close` exits 0 | release | 10d: `cleaned` |
  | `MarkOnly` | — | — | 10d: `cleaned` |

  A file or directory capture that does not verify is moved back with an exclusive rename and refuses with `BROT509`; if the move back fails because the original path was re-occupied, nothing is deleted: the row becomes `held`, the object `quarantined`, and the refusal names both paths.
- **10d. Finish.** In one transaction, which requires the object's `clean_claims` row and, for quarantine and hard, its `pending` row still to exist (otherwise `BROT508`: the filesystem is left as it is, both paths are reported, and `doctor --fix` ends the object by its no-claim-row rule, §8.3): the final status; the row to `held` with `moved_at`, or to `purged` with `closed_at` for `hard`; the `clean` action, whose `detail` records the mode, the effects, each backup ref with its SHA, and the cleared refusal keys; delete the claim row.
- **10e. Unlock.** Release the lock after 10d or after a release.

**Release** is the one way to end a claim without cleaning. A step-10b refusal, any effect error before its point of no return, and SIGINT or SIGTERM before a point of no return all use it. In one transaction: set the status back to the claim's prior status and re-derive it with the facts in hand (§3.5); mark a `pending` row `abandoned` (nothing was moved); append a `clean` action with `detail` `{"outcome":"released","code":…}`; delete the claim row. Then unlock (10e). A second `object clean` after a release is not refused with `BROT508`.

**Signals.** brot checks for a pending SIGINT or SIGTERM before each effect. Before any point of no return it releases and exits 130 or 143 (`BROT901` / `BROT902`). After one, it finishes step 10d and then exits 130 or 143; a `hard` deletion stops mid-way and ends as the effect table says. A crash leaves the claim and the lock file in place; the lock is freed by the operating system, and `doctor --fix` recovers from the claim row (§8.3).

**While an object is `cleaning`,** every write that could make it uncleanable or change its plan refuses with `BROT508` (§9.4). The lock, not the status, is what tells a live clean from a crashed one: `doctor --fix`, `object restore` and `quarantine purge` must `try_lock` the same file first and only report when it is held.

### 9.2 Override gate (stage 7)

**Pending owner decision Q-C** (what an override clears). Working default: option A, below. This departs from FR-DEL-9's wording, under which `--force` and `--force-agent` alone "both override type-check and sanity-pass refusals" and only `--force-agent` needs `--reason`: here an override also needs `--override <key>`, five type-check keys are not overridable, and a human `--force` needs a reason too (§9.7).

- An override clears only the refusals it names, with a repeatable `--override <key>` beside `--force` or `--force-agent`. A key is the refusal key printed with every overridable refusal, `<code>:<reason>`, for example `--override BROT504:dirty-tree`.
- `--force` only from a `human` caller with stdin on a TTY; otherwise `BROT402`, exit 4. `--force-agent` needs no TTY.
- Both take `--reason <text>`. `--force-agent` without `--reason` is `BROT201`, exit 2. A human at a TTY without `--reason` is prompted for one line on stderr; under `--no-input`, or on an empty line, that is `BROT205`, exit 2. Under `--dry-run` there is no prompt and no reason is needed.
- `--override` without `--force` or `--force-agent`, `--force` or `--force-agent` without any `--override`, and a key that is not overridable are each `BROT201`, exit 2. A key that matches no refusal of an object clears nothing there and is listed as unused.
- An override is recorded in the plan here and persisted in step 10a as one `override` action with the session, trust, reason, each cleared key, and the effect variant it selected. A released attempt keeps its `override` action (history is append-only). `object list` shows `! overridden` on an object for as long as its row holds any `override` action.
- No key clears the deny list (6c, 6d), the contained-object refusals (6e), or any refusal of stages 1, 2, 3 or 10.

| Key | Raised in | When | Overridable | Effect variant when cleared |
|---|---|---|---|---|
| `BROT504:dirty-tree` | 4 | worktree `git status` lists changes or untracked files | yes | `git worktree remove --force` (one `--force`) |
| `BROT504:submodules` | 4 | worktree has an initialized submodule | yes | `git worktree remove --force` |
| `BROT504:ignored-files` | 4 | worktree has ignored entries outside `delete.worktree-disposable` (**Pending owner decision Q-B**) | yes | none: plain `git worktree remove` deletes ignored files |
| `BROT504:unpushed-commits` | 4 | worktree HEAD has commits on no remote-tracking ref | yes | none: HEAD is always pinned by a backup ref |
| `BROT504:unmerged` | 4 | local branch neither merged into its base nor on a remote | yes | none: the same `update-ref` transaction |
| `BROT504:no-check` | 4 | `custom` object with no check command | yes | none (`MarkOnly`) |
| `BROT504:locked` | 4 | worktree is locked | **no**: run `git worktree unlock` first; brot never passes `--force` twice | — |
| `BROT504:hidden-changes` | 4 | worktree has `skip-worktree` or `assume-unchanged` entries | **no**: clear the bits first | — |
| `BROT504:unborn-head` | 4 | worktree HEAD has no commit | **no** | — |
| `BROT504:checked-out` | 4 | local branch is checked out in any worktree | **no** | — |
| `BROT504:remote-url` | 4 | remote branch's remote has other than one push URL, or its push or fetch URL differs from the recorded URL | **no** | — |
| `BROT506:escaping-symlink` | 6b | a symlink in a recursive delete points outside the root | yes | none |

### 9.3 `--dry-run` is read-only

A dry run writes nothing anywhere (FR-DEL-5, C5):
- The database opens read-only. A database behind the binary's schema is reported and the run stops with `BROT501`, exit 5, like a report-only `doctor` (§4); it never migrates or writes a backup.
- With no database file at all, nothing is registered: every ID is `BROT301`, exit 3, and no file or directory is created.
- An unknown calling session is shown as unknown and not inserted (§10.2's auto-create is skipped).
- Stage 2 reports its correction; stage 7 validates the override flags, does not prompt for a reason, and persists nothing.
- Blockers whose evaluation would run a check command are not evaluated (step 2c), so no `check-run` action is written.
- Every read-only `git` call, in every run, uses `git --no-optional-locks` (equivalently `GIT_OPTIONAL_LOCKS=0`), so `git status` never refreshes the index.
- The only fetch is in step 10c, after the dry-run exit.
- The dry run exits at stage 8, before the confirm prompt, so it never prompts and never fails with `BROT205`.

### 9.4 Commands by object status

Each cell is what the command does for an object in that stored status. "Hook" means a registration that arrives through `brot hook`: hooks fail open (FR-HOOK-8), so where the CLI refuses, the hook records nothing, writes the refusal to `hook.log` with `outcome=error`, and exits 0.

| Command | `active` | `blocked` | `ready` | `keep` | `cleaning` | `quarantined` | `cleaned` | `gone` |
|---|---|---|---|---|---|---|---|---|
| `object clean` | pipeline | pipeline (stage 3 refuses while a blocker is open) | pipeline | `BROT503` | `BROT508` | `BROT503`: restore or purge it | `BROT503` | `BROT503` |
| `object restore` | `BROT301` (no `held` row) | `BROT301` | `BROT301` | `BROT301` | `BROT508` | restores the `held` row (§9.5) | `BROT301` | `BROT301` |
| `quarantine purge` | no `held` row | no `held` row | no `held` row | no `held` row | skipped and reported (lock held, row `pending`) | purges a `held` row past retention; skipped and reported while its lock is held | no `held` row | no `held` row |
| `object mark-cleaned` | as built (§11; `BROT503` while still present) | as built | as built | `BROT503` | `BROT508` | `BROT503`: purge it instead | as built | as built |
| `object update --status keep`, `object validate --keep` | pins | pins | pins | `BROT503` | `BROT508` | `BROT503` | `BROT503` | `BROT503` |
| `object update --status active` (unpin; `agent`/`human` only) | `BROT503` | `BROT503` | `BROT503` | unpins | `BROT508` | `BROT503` | `BROT503` | `BROT503` |
| `object validate` | allowed | allowed | allowed | allowed | `BROT508` | allowed | allowed | allowed |
| `blocker add`; `object register --blocked-by-*` | allowed | allowed | allowed | allowed | `BROT508` (hook: not recorded) | allowed | allowed | allowed |
| `object register` (same locator, no blockers) | merges | merges | merges | merges | `BROT508` (hook: not recorded) | records the registration; status stays `quarantined` until purge or restore | revives to `active` (but see the next row) | revives to `active` (but see the next row) |
| `object register` inside another `cleaning` object's roots: a new path, or a revival of a `cleaned`/`gone` object | — | — | — | — | — | — | `BROT508` (hook: not recorded) | `BROT508` (hook: not recorded) |
| `blocker resolve`, `object note`, `object link` | allowed | allowed | allowed | allowed | allowed | allowed | allowed | allowed |
| Existence reconciliation (`clean` stage 2, `doctor --fix`) | `gone` when missing | `gone` when missing | `gone` when missing | stays `keep`; reported | never; claim recovery only (§8.3) | stays; reported | stays | — |
| `doctor --fix` recovery | — | — | — | — | from the claim row, only when the lock is free (§8.3) | `held`-row rules (§8.3), only when the lock is free | — | — |

"As built" means the P02 behavior of `object mark-cleaned` described in §11 and §14 `BROT503`. P05 adds the `quarantined` refusal; today that command would overwrite `quarantined`.

### 9.5 Modes (FR-DEL-10–14)

For `file` and `directory`, the mode is resolved in this order: the `--mode` flag, then the per-type config key, then the global config key, then the default `quarantine` (FR-DEL-10). A project config may not choose `hard` (§13).

**Exclusive rename.** Every rename below is relative to an opened parent directory, never follows a symlink, and never replaces an existing entry: `renameat2(RENAME_NOREPLACE)` on Linux, `renameatx_np(RENAME_EXCL)` on macOS, through a safe wrapper crate (`rustix`), because the workspace forbids `unsafe` (R06). `EEXIST` means the destination is occupied; a dangling symlink counts as occupied. A filesystem that does not support the exclusive form refuses with `BROT509`; there is no fallback to a plain rename (V10).

- **`quarantine`.** **Pending owner decision Q-A** (cross-volume quarantine). Working default: option A, quarantine never copies. This departs from FR-DEL-14's "copy, then verify, then delete" (§9.7).
  - Location. When the item's parent directory has the same `st_dev` as `<data>/brot/quarantine/`, the item path is `<data>/brot/quarantine/<obj-id>/<n>/<basename>`. Otherwise it is `<parent>/.brot-quarantine/<obj-id>/<n>/<basename>`, on the item's own volume. `<n>` is the `quarantine_items.id` of the row written in step 10a. A `.brot-quarantine/` directory is created with `mkdirat` when absent; one that exists but is not a real directory owned by the current user refuses with `BROT509`. A rename that still fails with `EXDEV` (two mounts of one filesystem) moves nothing and releases with `BROT101`.
  - Capture, then verify (step 10c). Check that the parent directory still has its step-6a identity, exclusive-rename the root into the item path, then `fstatat` the item and re-walk it: its identity `(st_dev, st_ino, file type)` and manifest must equal step 6a's. A mismatch moves it back (exclusive rename) and refuses with `BROT509`.
  - Retention defaults to 14 days (FR-DEL-14). Nothing expires on its own.
  - FR-DEL-14 says a cross-volume quarantine is "a copy, then verify, then delete". With option A brot never copies. Departure listed in §9.7.
- **`trash`:** the `trash` crate (5.3.0; the README says "The library supports Windows, macOS, …"), compiled only for `target_os = "macos"`. Choosing it on Linux is `BROT203`, exit 2 (FR-DEL-12). `trash` skips the capture: the item stays recoverable from the Trash. Step 10b still runs.
- **`hard`:** capture exactly as `quarantine` does (same row, same location, same verification), then exclusive-rename the item directory `<…>/<n>/` to `<…>/<n>.purging` and remove it recursively from the opened directory, never following symlinks and never crossing an `st_dev` boundary (FR-DEL-13). Step 10d marks the row `purged` and the object `cleaned`. Deleting from the brot-owned location, instead of the original path, means a path swapped after verification is never what gets removed.

**`brot object restore <id>`** (FR-DEL-11). Take the object's lock with `try_lock` (held: `BROT508`). It keys on the object's `held` row (none: `BROT301`). The row's `quarantine_path` must lie inside `<data>/brot/quarantine/` or inside the `.brot-quarantine/` directory of the original path's parent, and the item must not be in `<n>.purging`; otherwise `BROT509`. A missing item path, or a missing quarantine directory above it (an unmounted volume), refuses with `BROT509` and changes nothing; `doctor --fix` applies the `held`-row rules (§8.3). Restore is one exclusive rename from the item path to the original path: `EEXIST`, or a missing parent directory, refuses with `BROT507`. Then one transaction: the row to `restored` with `closed_at`, the object to `active` re-derived (§3.5), and a `restore` action. Finally restore removes the emptied `<n>/` and `<obj-id>/` directories, and an emptied `.brot-quarantine/`, each with `rmdir` (which leaves a non-empty directory alone), so an empty quarantine directory never keeps blocking a clean of its parent (step 6d). No row with method `copy-verify-delete` is ever written (Pending owner decision Q-A).

**`brot quarantine purge [--older-than D]`.** For each `held` row whose `moved_at` is older than the window: take the object's lock with `try_lock` (held: skip and report; the command then exits 1, R6.3); check containment as restore does (`BROT509`); a missing item or quarantine directory is skipped and reported (`BROT509`), the row unchanged; exclusive-rename `<…>/<n>/` to `<…>/<n>.purging`; remove it recursively, never following symlinks and never crossing an `st_dev` boundary (a boundary stops the purge, leaves the remainder, and reports `BROT505`); then one transaction: the row to `purged` with `closed_at`, the object's status from `locate` on the original path (present: the path was re-created, so `active`, re-derived; absent: `cleaned`), and a `purge` action. Purge then removes the emptied `<obj-id>/` directory and an emptied `.brot-quarantine/` with `rmdir`, as restore does. Purge also removes the empty item directory of an `abandoned` row; a non-empty one is reported and left.

### 9.6 Guarantees and limits

What the pipeline guarantees:
- No path is deleted unless it was in the step-6a path set, unchanged at step 10b, and, for `quarantine` and `hard`, captured with the same identity and manifest in step 10c.
- No refusal deletes anything. Every refusal has a code.
- A claim always ends: in step 10d, in a release, or in `doctor --fix` recovery. The one wait is a claim whose evidence sits on an unavailable volume: it is reported and recovered when the volume returns.
- Every git branch and worktree HEAD that brot removes stays reachable under an immutable `refs/brot/backup/<obj-id>/<n>` ref, which brot never deletes in v1.
- Restore never replaces an existing entry.

What it does **not** protect against:
- A process that holds a file open keeps writing to it after the capture. In `quarantine` mode the writes land in the quarantined item; in `hard` mode they are lost with it.
- In `trash` mode there is no capture: a change between step 10b and `trash::delete` goes to the Trash with the item. It stays recoverable there.
- A process that writes into the brot-owned item path, or into `<n>.purging`, after verification.
- A hostile process running as the same user. Such a process can edit the config and the database directly (D-5). The pipeline protects against accidents and concurrent agents, not against that.
- Ignored files under `delete.worktree-disposable` paths are deleted with a worktree without refusal (Pending owner decision Q-B). A file created in such a path after step 10b is deleted too: from step 10b onward the worktree relies on `git worktree remove` itself refusing.
- The "commits on a remote" worktree check reads local remote-tracking refs, which can be stale (NFR-2 allows no extra network call). The real recoverability guarantee is the HEAD backup ref. Deleting `refs/brot/backup/*`, or the repository, removes it.
- A remote branch's lease protects that one ref. Server-side rules can still refuse the push (`BROT103`).
- A filesystem without an exclusive rename cannot use `quarantine` or `hard` (`BROT509`); `trash` remains on macOS.
- A `.brot-quarantine/` directory (Pending owner decision Q-A) is protected from brot only. Deleting it or its volume by other means loses those items.
- A hook registration refused while an object is `cleaning` is lost; `doctor --discover` finds the path again (FR-STAT-3).
- Retention is not backup: a `held` item is removed by `quarantine purge` after the window.
- A `held` item is not re-verified at restore: content changed inside the quarantine area by another process is restored as it is.
- A `hard` or purge remainder that cannot be deleted (for example `EACCES`) stays `held` and is reported on every purge until someone fixes the cause.

### 9.7 Departures from the requirements (pending owner approval)

`docs/requirements.md` is unchanged. These resolutions depart from a requirement's literal wording:

| Requirement | Literal wording | Design | Why | Decision |
|---|---|---|---|---|
| FR-DEL-7 | backup ref `refs/brot/backup/<object-id>` | `refs/brot/backup/<object-id>/<n>`, one immutable ref per attempt, created only if absent, recorded with its SHA in the `clean` action (§6.2) | A re-registered object cleaned twice would overwrite the first backup (Codex B12, Claude B8) | owner approval |
| FR-DEL-9 | `--force` and `--force-agent` "both override type-check and sanity-pass refusals"; `--reason` required for `--force-agent` | An override clears only the refusals named with `--override <key>`; some type-check refusals are not overridable (`locked`, `hidden-changes`, `unborn-head`, `checked-out`, `remote-url`); a human `--force` also needs a reason, prompted at a TTY (§9.2) | One flag cleared refusals the caller never saw and selected `git worktree remove --force` (Claude B3); a human override had no reason source (Codex M18) | **Q-C** |
| FR-DEL-14 | "A cross-volume quarantine is a copy, then verify, then delete" | Quarantine never copies: the item goes to `.brot-quarantine/` on its own volume (§9.5) | The copy path cannot be made loss-free (Codex B3, B4; Claude B5) | **Q-A** |
| FR-DEL-3a | "only `brot restore` and `brot purge` may remove entries of the quarantine area" | `object clean --mode hard` also removes the item it has just captured into the quarantine area, by the purge procedure (§9.5) | Deleting from the brot-owned location after capture-then-verify, not from the original path, is what makes a swapped path harmless (Codex B1) | owner approval |
| FR-DEL-4 (`worktree`) | refuses on uncommitted or untracked changes and unreachable commits | also refuses on ignored files outside a disposable list, a locked worktree, initialized submodules, hidden index entries and an unborn HEAD (§6.2) | Stricter than the requirement, so not a contradiction; listed because ignored files is an owner decision | **Q-B** for ignored files |

---

## 10. Hook integration

### 10.1 Entry point and event model (FR-HOOK-1)

`brot hook <harness> <event>` reads at most 1 MiB of JSON from stdin. It normalizes the payload into one `HookEvent` enum, handles it, and writes harness-correct JSON (or nothing) to stdout.

`HookEvent` variants: `SessionStart{source}`, `SessionEnd{reason}`, `ToolUsed{tool, input, output, failed}`, `SubagentStart{child}`, `SubagentStop{child}`, `Compacted`, `ExecutionEnded{reason}` (OpenCode), `Unknown{name}`.

Per-harness adapters live in `core::hook::{claude_code, codex, opencode, muse}`. Each is a pure `fn parse(event: &str, payload: &Value) -> HookEvent` plus a `fn render(out: &HookOutput) -> Option<Value>`. They are fixture-tested from captured payloads (FR-HOOK-10).

**Fail-open (FR-HOOK-8).** Every path through `brot hook` exits 0, including:
- a parse error;
- an unknown event;
- a locked database;
- a schema-behind database;
- a panic, which is caught by `catch_unwind` at the hook boundary.

Failures are appended to `$XDG_STATE_HOME/brot/hook.log` and recorded in `hook_events` with `outcome=error` when the database is reachable. Unknown event names, including a future `pre-tool` from T4's HC-07a, are `outcome=ignored` and produce no output. `brot` therefore never breaks a hook declaration it does not yet handle (see §15, C-1).

**Budgets.** Measured by a `slow`-class benchmark test on every milestone that touches hooks:

| Path | Budget | Work allowed |
|---|---|---|
| `PostToolUse` / `execute.after` | < 100 ms p95 (FR-HOOK-7) | Parse, recognizers, at most one `git rev-parse` / `realpath`, one `BEGIN IMMEDIATE` transaction. No network. |
| `SessionEnd` | < 1 s (FR-HOOK-6) | One transaction; no process spawn. |
| `SessionStart` | < 1 s, so it stays inside the shortest end budget as well | One transaction, one `ps` for the PID start time, a context render from stored rows, one detached spawn (§5). |

### 10.2 Calling context (FR-HOOK-5, D-14)

`ContextResolver` in core resolves the session in this order: `--session` flag → `BROT_SESSION` → `CLAUDE_CODE_SESSION_ID` → `CODEX_THREAD_ID` → `MUSE_SESSION_ID`. The harness is taken from whichever source matched. A `--session` or `BROT_SESSION` value can be a `ses_<n>` ID or `<harness>:<harness-session-id>`.

When none is set:
- stdin is a TTY → actor `human`;
- otherwise → `unattributed`.

`--as-human` is accepted only with a TTY on stdin. `--on-behalf-of user` sets `agent-requested`. A session ID that resolves to no known session is registered on first use as `start_source=unknown`, so explicit registration never fails on a missed `SessionStart`. Inside `brot hook`, the payload's session ID is authoritative and the environment is ignored.

### 10.3 Per-harness mapping (FR-HOOK-11–19, gap table §5.2)

| Harness | Events `brot hook` handles (FR-HOOK-19) | Session-link sources | Context out |
|---|---|---|---|
| Claude Code | `session-start`, `session-end`, `post-tool-use`, `post-tool-use-failure`, `subagent-start`, `subagent-stop`, `post-compact` | `spawned`: subagent events (`session_id` = parent, `agent_id` = child). `continues` on `/clear`: same-process rule (below). Fork: FR-HOOK-3 transcript read, best-effort. | `hookSpecificOutput.additionalContext` |
| Codex | same names | `spawned`: subagent events. Fork: rollout `session_meta.forked_from_id` (JSON key ❓, FR-HOOK-3). | `additionalContext`; the FYI stays under its ~2,500-token cap by truncating to counts plus the first 10 items |
| OpenCode | `session-created`, `session-forked`, `execution-ended`, `session-deleted`, `tool-after` (sent by the T4 plugin from V2 events) | `spawned` / `forked_from`: `parentID` on `session.created` / `session.forked` (FR-HOOK-11) | Plugin calls `session.hook("context")` with `brot`'s rendered text |
| Muse | same as Claude Code | `spawned`: `parent_session_id` ❓; fork/resume: `previous_session_stream` ❓ (FR-HOOK-3, 10) | `additionalContext` |

- **Same-process `continues` rule (Claude Code, Codex).** `/clear` produces `SessionEnd reason=clear` for the old ID, then `SessionStart source=clear` for a new ID, from the same harness process. If the new session's `harness_pid` and `harness_pid_started` match a session that ended with reason `clear` in that same process, `brot` records `continues` with `link_source=inferred, rule=same-process-clear`. Two identical facts about one process are an exact reference, not a time-based guess. If either fact is missing, no link is made. That `/clear` gives a new ID with this event order is documented in `research/claude-code.md`; Codex's order is ❓ and is verified in P04 before the rule is enabled for Codex.
- **Recognizers (FR-OBJ-9, 9a).** These are pure functions in `core::recognize`. They tokenize the Bash command with `shell-words` and split on `&&`, `;` and `|`. They match `git worktree add`, `git branch <new>`, `git checkout -b`, `git switch -c`, and `gh pr create` (taking the PR URL from stdout). File writes come from the harness's file-write tool input path; only paths outside any git work tree and outside the exclusion list are kept. "New file, not an edit" is decided from the tool response where the harness reports it (Claude Code `Write` response field ❓, verified in P04). Otherwise the recognizer registers nothing (no guessing). Cloud create commands come from configurable patterns (`recognize.cloud`), with none built in for v1. Every match registers with `source=hook`, `needs_validation`, and `origin=<event>:<rule>`.
- **OpenCode attribution (FR-HOOK-4).** The T4 plugin's `execute.before` hook prefixes the shell command with `BROT_SESSION=opencode:<sessionID> `. `brot` defines that exact format; T4 implements it.

### 10.4 Liveness (FR-HOOK-2, FR-SES-4, FR-OBJ-4d)

At `SessionStart`, `brot` records the harness PID and its start time from `ps -o lstart= -p <pid>`. The harness PID is the hook process's parent (`std::os::unix::process::parent_id`, safe). If that parent is a shell (`ps -o comm=` is `sh`, `bash`, `zsh`, or `dash`), `brot` steps up one more level with `ps -o ppid=`. That the parent chain reaches the harness is **inferred, not documented**, for every harness (V8). If the resolved process is not a known harness binary, `harness_pid` stays NULL. Liveness then uses only transcript staleness and the native session lists, and the same-process rule (§10.3) never fires. `brot doctor` reports that per harness.

A session is `presumed-dead` when all of these hold:
- the PID is gone, or its start time differs;
- the transcript mtime is older than `liveness.stale-after` (default 6 h);
- the harness-native list, where one exists, does not list it:
  - Muse: `muse sessions --json`;
  - OpenCode: `session_v2` in its DB, read-only.

Liveness is checked by `doctor`, by `object clean` (§9 step 2f: shown in the plan, never written), and by `session list`. Hooks never check it. `doctor --fix` marks the related objects of presumed-dead sessions `orphaned`. Nothing is auto-cleaned or reassigned. `object adopt` / `session adopt` append `adopt` actions (FR-SES-7).

### 10.5 Hook presence and trust (FR-HOOK-9, 17)

`brot` never writes harness config. `doctor` reads it:
- **Claude Code:** the plugin list via `claude plugin list --json` (❓, verified in P04), falling back to reading the plugin cache.
- **Codex:** `~/.codex/config.toml` `[hooks.state.*]` trusted hashes.
- **Muse:** `muse plugins` approval state.
- **OpenCode:** whether the plugin file is present.

"Firing" means a `hook_events` row within the last 24 h for that harness.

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
| `brot db export [--output-file P]` / `import --file P` / `prune --cleaned-before D` | Backup and pruning | NFR-STO-4, 7 |
| `brot doctor [--fix] [--discover] [scope flags]` | Recompute and reconcile; the R9.10 diagnostics command | FR-STAT-3, 9, 10 |
| `brot hook <harness> <event>` | Harness entry point; hidden from the top-level command list, documented in `brot help hook` | FR-HOOK-1 |
| `brot config view [--show-origin]` / `validate` | R5.7, R5.8 | NFR-3 |
| `brot completion <shell>` | `clap_complete` (R60) | NFR-4 |

Global flags (R4.1, R4.4, R4.5): `-h/--help`, `-V/--version` (`-o json` gives `{"version","commit","built"}`, T4 DEP-08), `-v/--verbose` (repeatable), `-q/--quiet`, `--debug`, `--config <path>`, `-o/--output table|json|jsonl|name`, `--json`, `--no-input`, `--session <id>`, `--as-human`, `--on-behalf-of user`. Command-local safety flags are `--dry-run`, `-f/--force`, `--force-agent`, `--override`, `--reason`, `-y/--yes`, and `--mode`.

The machine formats `json`, `jsonl`, and `name` are stable within a major version (R7.2, FR-STAT-4). The JSON schemas are `insta` snapshots, so a change shows up in review.

### 12.1a Command-local flags

Every flag is long-form kebab-case (R3.3). Short letters are only the reserved ones (R3.4). No boolean defaults to true, so no `--no-` negation is needed (R3.6). Repeatable flags take one value per use (R3.7).

| Command | Flag | Type / default | Notes |
|---|---|---|---|
| `object register` | `--type` | `file\|directory\|worktree\|branch\|pr\|cloud\|custom`, required | — |
| | `--subtype` | string | `custom` only |
| | `--repo`, `--remote` | path, name | `branch`; the remote URL is read from git |
| | `--note` | string | Appends a note in the same action |
| | `--blocked-by-pr`, `--blocked-by-path`, `--blocked-by-object` | exact reference, repeatable | Shorthand for `blocker add` |
| | `--provider`, `--account`, `--region`, `--resource-type`, `--resource-id`, `--delete-command`, `--check-command`, `--check-timeout` | cloud fields (P06) | Command flags take argv as a JSON array string, never a shell string |
| `object list` | `--status`, `--type` | enum, repeatable | — |
| | `--all`, `--session <id>` | scope (FR-OBJ-13) | `--session` is the global calling-session flag; `--all` widens past it (not rejected) |
| | `--sort-by` | `id\|status\|updated` (default `id`) | R7.11 |
| `object update` | `--status keep\|active` | enum | Other statuses are set only by `brot` |
| `object validate` | `--keep` | bool | — |
| `object clean` | `--mode` | `quarantine\|trash\|hard` | Defaults from config (§13) |
| | `--dry-run`, `-y/--yes`, `-f/--force`, `--force-agent`, `--reason <text>`, `--fail-fast` | bool / string | §9 stages 7–9; R6.3. `--reason` goes with either override; a human `--force` without it is prompted (§9.2) |
| | `--override <key>` | repeatable string, `<code>:<reason>` | Names one refusal an override clears; required with `--force` or `--force-agent` (§9.2, **Pending owner decision Q-C**) |
| `object mark-cleaned` | `--note` | string | — |
| `blocker add` | `--condition`, `--ref`, `--text` | §12.1 | `--condition` with `--ref` gives a checked blocker; `--text` gives an agent blocker |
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
| Quarantine, migration backups, per-object locks | `$XDG_DATA_HOME/brot/quarantine/`, `…/brot/backups/`, `…/brot/locks/obj_<id>.lock` (§9 step 10a). Items on another volume go to `<parent>/.brot-quarantine/` beside them (§9.5, Pending owner decision Q-A) |
| User config | `$XDG_CONFIG_HOME/brot/brot_config.toml` |
| System config | each `$XDG_CONFIG_DIRS/brot/brot_config.toml` |
| Project config | nearest `.brot/brot_config.toml` walking up from cwd, stopping at the repository root (R5.2) |
| Hook log, crash record | `$XDG_STATE_HOME/brot/hook.log`, `…/brot/crash.jsonl` (R67's crash-record slot, now located by R57's state dir) |

Paths are resolved by one `Dirs` value built once with `etcetera` 0.11.0 `choose_base_strategy()` (R57). On macOS this still gives the XDG paths above, as NFR-STO-5 requires.

**Precedence (R5.1)**, highest first: flags, then environment, then project config, then user config, then system config, then built-in defaults.

Environment variables are a curated set (R5.4): `BROT_DB`, `BROT_CONFIG`, `BROT_SESSION`, `BROT_OUTPUT`, `BROT_LOG_LEVEL`.

**Safety rules on merging** (documented per R5.1's "different merge strategy" allowance):
- `deny.paths` and `deny.prefixes` arrays **concatenate** across every layer, on top of the built-in list. Only the user and system config files may set `deny.unprotect`, which removes exact entries (FR-DEL-3's "a human first edits the deny list in config"). It is never read from project config, flags, or the environment.
- A project config file may not weaken deletion or cause network calls, because a cloned repository can carry one. Each of these keys in a project file is `BROT203`, exit 2:
  - `delete.mode = "hard"`, and `hard` for any type under `[delete.mode-by-type]`;
  - `delete.quarantine-retention` (any value: a short window would let the default `quarantine purge` remove every held item);
  - `delete.worktree-disposable` (it decides which ignored files a worktree clean deletes; Pending owner decision Q-B);
  - `evaluate.triggers`;
  - `deny.unprotect` (already never read from project config, flags or the environment; rejected, not ignored).
- **What the deny list protects** (§9 step 6d). Every entry is canonicalized with the `file` locator function and matched in both its written and its canonical form, so `/etc` also matches `/private/etc` on macOS and a symlinked `$HOME` matches through its target. Besides the FR-DEL-3a defaults, the list always holds the resolved database path (`BROT_DB` or the default) with its `-wal` and `-shm` files, the data dir with its backups and locks, the config directory and files of every layer (including `BROT_CONFIG` and every project `.brot/`), every path inside a primary repository's git directory, and every `.brot-quarantine/` directory.
- **Mount points** are treated as deny entries: a clean refuses when a root is a mount point or its tree crosses an `st_dev` boundary (`BROT505`, §9 step 6c), and no override clears that.
- A project config **may** set `delete.mode` to `quarantine` or `trash`, per type. This is T4 C-3 (a project-level default mode), met by R5.1's mandatory project layer rather than by a requirement change.

```toml
# ~/.config/brot/brot_config.toml — every key with its default
[delete]
mode = "quarantine"                 # quarantine | trash | hard
quarantine-retention = "14d"         # user/system config only
worktree-disposable = ["target/", "node_modules/", ".venv/", "build/", "dist/", "__pycache__/", ".DS_Store"]  # user/system only; Q-B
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

- **Catalog.** `ErrorCode` is a `#[non_exhaustive]` enum in core with `const fn as_str()` returning `BROT` plus three digits. It is append-only and pinned by a row test (R67): a code is never renumbered or reused, and new codes are appended (`BROT509` arrives with P05). The hundreds digit equals the exit code for 1xx–5xx.
- **Exit codes:** `0`, `1`, `2`, `3`, `4`, `5`, `130`, `143` (R6.1).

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
| `BROT205` | 2 | Consent or a required answer not given: prompting unavailable (`--no-input`, no TTY), a declined confirmation, or an empty override reason (§9 stages 7 and 9) |
| `BROT301` | 3 | Object, session, or blocker not found; also `object restore` on an object with no `held` quarantine row |
| `BROT401` | 4 | `gh` not authenticated |
| `BROT402` | 4 | Trust level not allowed for this action (check command, `--as-human`, `--force` without TTY, `object validate` or unpin from a `hook`/`unattributed` caller) |
| `BROT501` | 5 | Database schema newer than this binary; also a schema behind the binary under a read-only run that may not migrate (`object clean --dry-run`, §9.3) |
| `BROT502` | 5 | Stored status was stale; corrected (only reported under `--dry-run`), clean refused (FR-OBJ-4c). Also an existence that cannot be confirmed (missing parent directory, §9 step 2b): refused, nothing written |
| `BROT503` | 5 | Not cleanable: blockers, `needs_validation`, or `keep`; also `object mark-cleaned` finding the object still present (the check is recorded), a pin or unpin from a status that does not allow it (§2), and `object mark-cleaned` on a `keep` object (unpin it first). From P05: a clean of a `quarantined`, `cleaned` or `gone` object and a `mark-cleaned` of a `quarantined` one (§9.4), and a clean whose path set holds another registered object that is not `cleaned` or `gone` (§9 step 6e) |
| `BROT504` | 5 | Type check refused. Each refusal carries a key (`BROT504:<reason>`); §9.2 lists which keys an override can clear |
| `BROT505` | 5 | Deny list, including a mount point, a linked worktree in a path plan, and a brot-owned path (never overridable) |
| `BROT506` | 5 | Sanity pass refused: an escaping symlink (overridable with `BROT506:escaping-symlink`) |
| `BROT507` | 5 | Remote branch moved (fetched head differs from the plan, or the lease failed), or restore target occupied (including a dangling symlink) or its parent directory missing |
| `BROT508` | 5 | Object is being cleaned, restored or purged (its lock is held, or it is `cleaning`), or its cleanability changed between check and claim, or an overlapping object is `cleaning` (§9 steps 6e and 10a, §9.4) |
| `BROT509` | 5 | Target changed, or could not be bound to its record, between check and act: locator form (step 2a), path set or manifest (step 10b), identity after capture (step 10c), a backup ref or HEAD that moved, a quarantine path outside the quarantine areas, or a filesystem without an exclusive rename (§9) |
| `BROT901` / `BROT902` | 130 / 143 | SIGINT / SIGTERM (`signal-hook`) |

- **Signals.** A pending SIGINT or SIGTERM ends a blocked wait and aborts a write before it commits, so the transaction rolls back and the command exits 130 or 143 (`BROT901` / `BROT902`). Once a write has committed, or when the command otherwise succeeds, the signal is ignored and the normal exit status stands. `object clean` adds one rule: a signal during stage 10 releases the claim, or finishes it after a point of no return, before exiting (§9.1 "Signals").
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
| DEP-03 hook entry point | `brot hook <harness> <event>`, with event names per §10.3. Plugin version: the payload's plugin-root variable (`CLAUDE_PLUGIN_ROOT`, `PLUGIN_ROOT`, `MUSE_PLUGIN_ROOT`) is read to locate the manifest and stored in `hook_events.plugin_version`. |
| DEP-13 | `hook_events` table; `brot session view <id>` shows events received. |
| HC-07a / conflict C-1 (pre-tool pass-through) | **Compatible without a requirement change.** `brot hook <h> pre-tool` is accepted as an `ignored` event (§10.1). Shipping that hook declaration is T4's call. FR-HOOK-16 still holds, because `brot` installs nothing and acts on nothing pre-tool. |
| C-3 project-level default mode | **Met** through R5.1's project layer (§13). |
| C-2 stored cleanup policy, C-4 worktree archive and local-branch backup modes | **Not adopted.** They reopen D-3 and D-4, which this phase does not do. Partial seams already exist: local-branch backup refs (§6.2), and config layering a policy key could join. Reopening either is an owner decision for a later phase. |
| OpenCode env injection | Exact prefix format `BROT_SESSION=opencode:<sessionID> ` (§10.3). |
| Command spellings | Use §12.2's canonical paths. |
| Override surface (§9.2, Pending owner decision Q-C) | An agent override is `--force-agent --override <key>… --reason <text>`; the skill must pass each refusal key it means to clear, as printed by `--dry-run`. |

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
| Not covered by the blueprint | `rusqlite` 0.41.1 + `rusqlite_migration` 2.7.0 (Q25.A); `trash` 5.3.0 (macOS); `shell-words`; `jiff`; `toml`; `rustix` (facade only, P05, V10) | Exact versions for `shell-words`, `jiff` and `toml` are chosen at P01, and for `rustix` at P05-T01; all are pinned in `Cargo.lock` |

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
| FR-OBJ-4c | §9 stage 2 (steps 2a–2g) | P05 |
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
| FR-OBJ-7c | §9 stage 3, step 6e | P05 |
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
| FR-DEL-1 | §9 stage 6 (steps 6a–6e), step 10b | P05 |
| FR-DEL-2 | §9 step 6b | P05 |
| FR-DEL-3 | §9 step 6d, §13 | P05 |
| FR-DEL-3a | §9 steps 6c–6d, §13 | P05 |
| FR-DEL-4 | §6.2, §9 stage 4, §9.2 | P05 |
| FR-DEL-5 | §9 stage 8, §9.3, §6.3 C5 | P05 |
| FR-DEL-6 | §9 stage 1 | P05 |
| FR-DEL-7 | §6.2 remote branch, backup refs; §9.7 | P05 |
| FR-DEL-8 | §9 stage 9 | P05 |
| FR-DEL-9 | §9 stage 7, §9.2, §9.7 | P05 |
| FR-DEL-10 | §9.5, §13 | P05 |
| FR-DEL-11 | §9.5, §3.2 `quarantine_items` and migration 3, §8.3 recovery | P05 |
| FR-DEL-12 | §9.5 `trash` | P05 |
| FR-DEL-13 | §9.5 `hard` | P05 |
| FR-DEL-14 | §9.5 `quarantine`, §9.7 | P05 |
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
| V1 | Hook p95 under 100 ms with a fresh process, SQLite open, and one `git rev-parse` | P04 benchmark test; fallback: drop the `git rev-parse` and canonicalize lazily at `doctor` |
| V2 | Codex `/clear` event order and the same-PID fact (same-process rule) | P04, before enabling the rule for Codex |
| V3 | Claude Code `Write` response distinguishes create from edit | P04; if not, the file recognizer stays off for Claude Code (registers nothing) |
| V4 | Muse payload fields (FR-HOOK-10) | P04 first task: capture fixtures with `muse plugins hook test` |
| V5 | `CODEX_THREAD_ID` and `MUSE_SESSION_ID` reach the agent shell | P04 `doctor` attribution check + manual verification |
| V6 | `claude plugin list --json` exists for trust reporting | P04; fallback: plugin cache read |
| V7 | `rusqlite` 0.41.1 builds `bundled` on macOS arm64 and Linux x86_64 at MSRV 1.96 | P01 CI |
| V8 | The hook's parent (or grandparent, through a shell) is the harness process, for every harness. The same-process `continues` rule and PID liveness depend on it. | P04 test per harness. Fallback: `harness_pid` NULL, no same-process links, liveness from transcript and native lists only (§10.4); `doctor` reports it |
| V9 | Whether any harness gives its agent shell a TTY on stdin. D-14 trust (`human` vs `unattributed`) and the R8.1 prompt both depend on it. | P02 manual check in all four harnesses. If one does, attribution must come from its session variable (FR-HOOK-5), and the skill passes `--yes` |
| V10 | `rustix` exposes the exclusive rename (`renameat2(RENAME_NOREPLACE)` on Linux, `renameatx_np(RENAME_EXCL)` on macOS) through a safe API, and each platform's test filesystem supports it (§9.5) | P05-T01 spike, before the capture code. If either is missing, `quarantine` and `hard` refuse with `BROT509` on that platform; no plain-rename fallback |
| V11 | `git fetch` with the explicit refspec and `-c …prune=false` settings prunes nothing under a user's `fetch.prune=true` (§6.2) | P05-TS06 real-git test |
