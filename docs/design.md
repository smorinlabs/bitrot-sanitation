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
| `FsPort` | `SystemFs` (uses `rustix` in the facade, so the core allow-list holds) | `lstat`/`fstatat`, `realpath`, `read_link`, walks relative to an open directory, exclusive rename (§9.5), remove, volume ID (`st_dev`); for the copy stage (§9.5): exclusive creation, extended attributes, file flags, flushing | no |
| `GitPort` | `GitCli`: spawns the user's `git` with `-C <repo>` and argument vectors, never a shell | Repo detection, worktree state, merge and reachability checks, `fetch`, leased push-delete, backup refs, `worktree remove` | only `fetch` and `push` (NFR-2b) |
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
| `branch` | Primary repo common dir + full ref; a remote branch adds the remote name and the remote URL. As built (v0.2.1): userinfo is stripped from a `scheme://` URL before it is stored; scp-style addresses and query strings are kept as git returns them. From P05, `locator_json` also records the remote's effective `fetch_url` and `push_url`, outside the key (§6.2 "Remote URLs"). Existence of a remote branch is read from the local remote-tracking ref only (no network): present means exists, and the `BROT503` refusal from `object mark-cleaned` hints at `git fetch --prune <remote>`; absent means unknown. When the stored repository is missing, a remote branch is unknown, because it may still exist on the server. As built (P03 review, D1): a local branch is then unknown too ("the repository <dir> is missing"), not gone, because the repository may be moved aside or on an unmounted volume; `object mark-cleaned` still finishes on unknown | `branch:/Users/s/c/x/.git#refs/heads/fix` · `branch:/Users/s/c/x/.git#refs/heads/fix@origin=https://github.com/o/x.git` |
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
                        │        └──► quarantined ──purge──► cleaned   (no registration since the move)
                        │                  │          └────► active    (registered again since the move, §3.4)
                        │                  └──restore──► active
                        └──release (refusal, effect error, signal)──► prior status (active or ready)
 active/blocked/ready ──(found missing by doctor or clean)──► gone
 keep, cleaning, quarantined, cleaned ──(found missing)──► unchanged; reported only
 active/blocked/ready ──(object update --status keep, validate --keep)──► keep   (never cleanable until unpinned)
 keep ──(object update --status active; agent or human only)──► active/blocked
 cleaned/gone ──(registered again)──► active
 gone worktree ──(found present again by clean, §9 step 2b)──► active + needs_validation
```

**Existence never overrides intent.** Only `active`, `blocked` and `ready` objects become `gone` when they are found missing, and only when the directory that contains them exists: a path whose containing directory is missing (an unmounted volume) is `unknown` and keeps its status. A `keep` object found missing stays `keep` and is reported: `keep` wins over existence until a caller unpins it. A `quarantined` object's original path is absent by design. `cleaning` is left only through §9 stage 10 or `doctor --fix` claim recovery. `cleaned` is final until a new registration revives it. This rule binds every writer, including P03's `doctor` (§8.3).

`cleaning` is written by the step-10a claim transaction (§9), together with a `clean_claims` row that records the prior status (§3.2, migration 4), before any effect runs. It is left by step 10d (the final status), by the release path (the prior status, re-derived), or by `doctor --fix` recovery from the claim row (§8.3). `derive_status` keeps `cleaning` as it is, so no other writer can end a claim. While an object is `cleaning`, writes that could change its plan refuse with `BROT508` (§9.4). `status_checked_at` and `status_reason` are written with every status change (FR-OBJ-4b). As built (v0.2.1): `status_checked_at` moves only on a status change or an existence check (`object mark-cleaned`); notes, links, blocker adds and a plain `object validate` move `updated_at` only. Pinning is allowed only from `active`, `blocked` or `ready`, and unpinning only from `keep`; any other current status refuses with `BROT503`, and `cleaning` with `BROT508`. Unpinning makes an object cleanable again, so it needs an `agent` or `human` caller (`BROT402`); pinning is open to every caller.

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

`synchronous = FULL` syncs with `fsync`, which on macOS does not ask the drive to persist. P05 sets `PRAGMA fullfsync = ON` for the two transactions of the copy stage that permit deleting one copy of an item (§9.5). No other connection sets it, and a hook never does.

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
  method TEXT NOT NULL CHECK (method IN ('rename','copy-verify-delete')),  -- 'rename' at capture; 'copy-verify-delete' once a transfer has closed (§9.5)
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

**Migration 4 (P05, not yet written).** P05 adds this forward-only step (§4) as `src/migrations/004_clean_claims.sql`. It adds no action name: the `action_log` `CHECK` list stays as it is, and the clean pipeline's outcomes (done, released, recovered, and the outcome of a transfer) live in `detail` of the existing `clean`, `update` and `doctor-fix` actions.

```sql
CREATE TABLE clean_claims (         -- §9 step 10a; one row per object in `cleaning`
  object_id    INTEGER PRIMARY KEY REFERENCES objects(id),
  leader_id    INTEGER NOT NULL REFERENCES objects(id),  -- the object named on the command line (its own ID for that object); claim group, §9 step 10a
  prior_status TEXT NOT NULL CHECK (prior_status IN ('active','ready','gone')),  -- restored by a release; 'gone' only for a stale worktree entry
  prior_reason TEXT NOT NULL,
  session_id   INTEGER REFERENCES sessions(id),     -- the claiming session; NULL for human / unattributed
  mode         TEXT CHECK (mode IN ('quarantine','trash','hard')),  -- NULL for types without a delete mode
  backup_ref   TEXT,                -- the planned refs/brot/backup/<obj-id>/<k>, for git types (§6.2)
  effect_started_at TEXT,           -- phase marker: before `git worktree remove`, `trash::delete` or `git push` (§9 step 10c)
  created_at   TEXT NOT NULL
) STRICT;

-- Identity of the quarantine directory (§9.5 "Identity check").
ALTER TABLE quarantine_items ADD COLUMN attempt_token TEXT;  -- random; also in the attempt directory's record.json
ALTER TABLE quarantine_items ADD COLUMN area_id       TEXT;  -- the ID in the area.json of the area that holds the item
-- Phase markers (§8.3). Each is committed in its own transaction before the step it permits.
ALTER TABLE quarantine_items ADD COLUMN capture_started_at TEXT;  -- before the capture rename
ALTER TABLE quarantine_items ADD COLUMN verified_at        TEXT;  -- after the post-capture verification; only a row with it is ever 'held'
ALTER TABLE quarantine_items ADD COLUMN destroy_started_at TEXT;  -- before the first deletion of `hard` mode or of a purge
ALTER TABLE quarantine_items ADD COLUMN restore_started_at TEXT;  -- before a restore's first step
-- The copy stage (§9.5: the transfer, and a restore across volumes).
ALTER TABLE quarantine_items ADD COLUMN transfer_started_at        TEXT;  -- before a transfer's first write in the central area; cleared when it closes or is abandoned
ALTER TABLE quarantine_items ADD COLUMN transfer_area_id           TEXT;  -- the central area's ID while a transfer runs
ALTER TABLE quarantine_items ADD COLUMN manifest_sha256            TEXT;  -- SHA-256 of manifest.json, for an item that was copied
ALTER TABLE quarantine_items ADD COLUMN source_delete_started_at   TEXT;  -- after the copy is flushed and verified, before the first deletion of a transfer's source
ALTER TABLE quarantine_items ADD COLUMN restore_publish_started_at TEXT;  -- after a cross-volume restore's staging copy is verified, before it is renamed into place
ALTER TABLE quarantine_items ADD COLUMN source_left_path           TEXT;  -- the attempt directory of a copy's source that could not be fully deleted (the latest one, §9.5)

-- One live quarantine row per object (§9 step 10a).
CREATE UNIQUE INDEX quarantine_items_one_live
  ON quarantine_items(object_id) WHERE state IN ('pending','held');
```

A claim row exists exactly while its object is `cleaning`: step 10a inserts it in the same transaction that writes `cleaning`, and step 10d, the release path and `doctor --fix` recovery delete it in the transaction that ends `cleaning`. `db prune` (P03) skips any object that has a `clean_claims` row or a `pending` or `held` quarantine row.

The block above is everything migration 4 adds: the table `clean_claims`, twelve columns on `quarantine_items`, and one index. The twelve columns are nullable because each is written only when its step is reached; `attempt_token` is written with every new row. A row without `verified_at` is never moved to `held` (§9.5). No column stores a mount point, a device number or an inode: a quarantine directory is identified by the two IDs it carries.

### 3.3 Indexes

`registrations(object_id)`, `action_log(session_id, object_id)`, `action_log(object_id, ts)`, `blockers(object_id, state)`, `session_links(src, kind)`, `objects(status)`. Migration 4 (P05) adds the partial unique index `quarantine_items_one_live`.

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
- **Sequence.** Any command except `brot hook …`, a report-only `brot doctor` (FR-STAT-9 writes nothing) and `brot object clean --dry-run` (§9.3: reports `BROT501` and stops) runs this sequence when `pending_migrations(conn) > 0`:
  1. Take an exclusive advisory lock on `<db-dir>/migrate.lock` (`<db-dir>` is the directory that holds the database file, §13) with `std::fs::File::lock` (safe std API, stable since Rust 1.89).
  2. Re-read `pending_migrations`. If it is now 0, another process migrated, so unlock and continue.
  3. Back up with `VACUUM INTO '<db-dir>/backups/brot-v<from>-<ts>-<pid>.db'`. SQLite documents that the output "is a consistent snapshot of the original database" and that the target must not already hold content. The PID in the name keeps names unique. `VACUUM` cannot run inside a transaction, which is why the backup comes before `to_latest`, under the file lock instead.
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

| Type | `check` (FR-DEL-4; refusal keys in §9.2) | `evaluate` conditions | `plan_clean` effects |
|---|---|---|---|
| `file`, `directory` | Sanity pass only (§9 stage 6) | `path-absent` | `Quarantine` / `Trash` / `Unlink` of the root, per mode (FR-DEL-10–14, §9.5). A `Quarantine` outside the central area's volume is followed by the transfer |
| `worktree` | In order, each a refusal key: the repository holds its own complete history (`partial-clone`, below); HEAD has a commit (`git rev-parse --verify --quiet HEAD`; else `unborn-head`); not locked (`git worktree list --porcelain`; else `locked`); no operation in progress: the worktree's git directory (`git rev-parse --git-dir`) holds none of `rebase-merge/`, `rebase-apply/`, `MERGE_HEAD`, `CHERRY_PICK_HEAD`, `REVERT_HEAD`, `BISECT_LOG`, `sequencer/`, `MERGE_AUTOSTASH` (else `operation-in-progress`: an autostash is a commit that no ref holds, and `git worktree remove` discards it); `git status --porcelain=v2 --untracked-files=all --ignore-submodules=none` is empty (else `dirty-tree`; the explicit flags override a user's `status.showUntrackedFiles=no`); no `assume-unchanged` entry (a lowercase tag in `git ls-files -v`) and no `skip-worktree` entry (tag `S`) whose path exists on disk (else `hidden-changes`; a sparse checkout's absent paths pass); no initialized submodule (a mode-`160000` entry in `git ls-files --stage` whose path holds a `.git`; else `submodules`); no initialized submodule holds a commit on no remote-tracking branch (`git -C <submodule> rev-list --all --not --remotes` prints nothing, for each initialized submodule and each submodule initialized inside one; the command also prints a commit that the remote holds only under a tag; else `submodule-unpushed-commits`, raised beside `submodules`); every commit on HEAD is on some remote-tracking ref (`git rev-list HEAD --not --remotes` is empty; else `unpushed-commits`). Files git ignores raise no refusal (owner decision D-B, §9.0); the plan lists them | `path-absent` | `GitBackupRefs` (HEAD and the worktree's private refs), then `GitWorktreeRemove`: git's own `git worktree remove <path>`, below. A worktree is deleted, never quarantined, and has no delete mode. A worktree whose directory is gone but which git still lists is `gone` (§9 step 2b); cleaning it drops the stale administrative entry ("Stale entry", below) |
| `branch` (local) | The repository holds its own complete history (`partial-clone`, below); not symbolic (`git symbolic-ref -q refs/heads/<name>` fails; else `symbolic-ref`); not in use by any worktree: no worktree has it checked out (`git worktree list --porcelain`), and no worktree's `rebase-merge/head-name`, `rebase-apply/head-name` or `BISECT_START` names it (else `checked-out`); at the recorded SHA, merged into its base (`git merge-base --is-ancestor <sha> <base>`) or on a remote (`git branch -r --contains <sha>`), else `unmerged`. The **base** is the target of `refs/remotes/<upstream remote>/HEAD` when the branch has an upstream and that ref exists, otherwise the primary worktree's HEAD branch; when neither resolves, only the "on a remote" test applies | `branch-merged` | `GitBranchDeleteLocal`: one ref transaction through `git update-ref --stdin` (below) that creates the backup ref and deletes exactly `refs/heads/<name>`, without following a symbolic ref, only if it still points at `<sha>`. Then `git config --remove-section branch.<name>`, best effort: a failure is recorded in the `clean` action's `detail` and is not an error. No `git branch -d`: it checks the configured upstream or HEAD instead of brot's predicate, and deletes without comparing the ref's old value. |
| `branch` (remote) | Local only (no network, C5): the repository holds its own complete history (`partial-clone`, below); the tracking ref, if present, is not symbolic (`symbolic-ref`); the remote has exactly one push URL, and its effective fetch and push URLs equal the recorded ones as strings ("Remote URLs", below; else `remote-url`) | `branch-merged` | `GitFetchPinned`, `GitBackupRef`, `GitPushDeleteLeased`, `GitTrackingRefDelete`, below. The plan's lease target is the tracking ref's SHA when one exists, otherwise "fetched at execution" |
| `pr` | None (closing is reversible) | `pr-merged-or-closed` | Stage 5 reads the state (`gh pr view <url> --json state`). Open: `GhPrClose` (`gh pr close <url>`). Merged or closed: `MarkOnly` |
| `cloud` | None | `cloud-gone` (runs the check command, if one is registered) | `PrintCommand` only (FR-CLOUD-3). Printing proves nothing was deleted, so brot takes no claim and writes no status: the object keeps its status until `object mark-cleaned` (P06). The final status after such a plan is never `cleaned` |
| `custom` | `no-check` unless a check command exists: needs a human `--force` or `--force-agent` with `--override BROT504:no-check` | — | `MarkOnly` (a recorded clean) |
| any | — | `object-cleaned` (evaluated by core from the store, not by a type) | — |

**Partial clones and other repositories that do not hold their own complete history** (`partial-clone`, not overridable). A backup ref keeps only objects that this repository holds itself. So every clean that relies on a backup ref (a remote branch, a local branch, a worktree) requires one property: this repository's own object store holds the complete history of every commit that the backup refs of this clean will point at. brot does not look for the signs of a repository that lacks history. It tests the property, with one direct check and three tests of what that check cannot see.

**The direct check.** For exactly the commits that the backup refs will hold, brot runs

```
GIT_NO_LAZY_FETCH=1 GIT_NO_REPLACE_OBJECTS=1 git -c core.commitGraph=false rev-list --objects --missing=error <commit>…
```

and the command must exit 0. `rev-list --objects` walks every commit that can be reached from the named commits, and every tree and every file content (blob) those commits use. `--missing=error` makes the first object that is not there an error. `GIT_NO_LAZY_FETCH=1` keeps git from fetching a missing object during the walk. `GIT_NO_REPLACE_OBJECTS=1` makes git ignore replace refs (`refs/replace/*`), which would let the walk follow a substitute commit in place of the one the backup ref names. `-c core.commitGraph=false` makes git open every commit object itself: where a repository has a commit-graph file, git otherwise takes a commit's parents and tree from that file and does not open the commit. brot passes object names (SHAs), never ref names, and reads only the exit status. The rest of the child's environment is described under "The environment of the four tests" (below).

| Clean | What is walked | Where the walk runs |
|---|---|---|
| Local branch | the branch's tip | The stage-4 check and its step-10b repeat. The ref transaction that follows deletes the branch only if it still points at that tip |
| Worktree | HEAD, and the object each private ref points at (the command accepts a commit, a tag, a tree and a blob; observed) | The stage-4 check and its step-10b repeat. For the walk, the check lists the private refs itself, with the `git for-each-ref` call of "Backup refs" (below). The ref transaction of step 10c verifies that HEAD and every private ref still have the values that were walked |
| Remote branch | the fetched tip | Step 10c, after `GitFetchPinned` and before `GitBackupRef` or any deletion ("Remote-branch effects", below). When a tracking ref exists, the stage-4 check and its step-10b repeat also walk the tracking ref's SHA, so a dry run already shows the refusal. With no tracking ref there is nothing to walk before the fetch, and the plan says that this check runs at execution. The walk of step 10c is the one that decides |

- **Any failure refuses.** A non-zero exit of any kind, or a walk that is stopped at the time limit of `GitCli` (120 s), raises `partial-clone`. brot does not try to tell a missing object from another failure. The message quotes git's first line, or says that the walk did not finish.
- **What it costs.** The walk reads the whole history behind those commits, not only what the clean changes: every commit and every tree, and it looks up every blob. A clean runs it two or three times. Measured on Apple git 2.54.0: 0.4 seconds for a synthetic history of 30,000 commits and 150,000 objects, with and without `-c core.commitGraph=false`. Nothing larger was measured. A repository whose walk does not finish within the limit cannot be cleaned by brot.
- **What was observed** (Apple git 2.54.0, scratch repositories, 2026-11-14). Exit 0 on a full clone. Exit 128 (`fatal: missing blob object …`) on a clone made with `--filter=blob:none`: with its configuration intact, with its remote removed and added again (no partial-clone setting is left), and after the pinned fetch. Exit 128 on a clone made with `--filter=tree:0`. With a replace ref that swaps the tip for a commit with an empty tree: exit 0 without `GIT_NO_REPLACE_OBJECTS=1`, exit 128 with it. With a commit-graph file present and one older commit object removed from the store by hand: exit 0 without `-c core.commitGraph=false`, exit 128 with it (`error: Could not read <commit>`); on a complete history the option changed neither the exit status nor the time. The first runs were made before that option and the narrower environment were added. The full clone, the clone with its remote removed and added again, the `--filter=tree:0` clone and the replace-ref case were run again with the final command and environment, with the same results.

**Three tests of what the direct check cannot see.** In each of these states the walk can exit 0 although the property does not hold. So each has its own test, in the stage-4 check and again in its step-10b repeat:
- **shallow:** `git rev-parse --is-shallow-repository` prints `true`. The walk stops at the shallow boundary (observed: exit 0 on a depth-1 clone). The backup ref reaches only the commits above the boundary, and a push of it is rejected;
- **borrowing objects:** `objects/info/alternates` in the common git directory lists an object store, or `GIT_ALTERNATE_OBJECT_DIRECTORIES` is set for the call. The walk finds the objects in the other store (observed: exit 0 on a `git clone --shared` clone). The donor's garbage collection does not consult this repository's refs, so it can delete the objects the backup ref points at;
- **a grafts file:** `info/grafts` exists in the common git directory. A graft gives a commit other parents, so the walk follows a history that the commits do not record. Observed: git 2.54.0 still honours the file. With a graft that cuts a tip's parents, `git rev-list --count <tip>` printed 1 for a history of 4 commits. The refusal itself has not been run by anyone.

**An early refusal.** A repository that is configured as a partial clone (`extensions.partialclone` is set, or any remote has `remote.<name>.promisor = true`) is refused in the stage-4 check before the walk runs. This saves the walk and gives a clearer message. It decides nothing: a filtered clone that has lost that configuration passes it, and the direct check refuses it.

**The environment of the four tests.** Every git call that the direct check and the three tests make runs with a narrower environment than the other calls of `GitCli`. brot asks the installed git which environment variables it ties to one repository (`git rev-parse --local-env-vars`) and removes every one of them from the child's environment, in addition to what `GitCli` removes for every call. Then it sets the two that the walk needs, `GIT_NO_LAZY_FETCH=1` and `GIT_NO_REPLACE_OBJECTS=1`. brot reads the list from the installed git and keeps no list of its own, so a variable that a later git adds is removed too. If the list cannot be read, the tests cannot run, and the clean refuses with `partial-clone`.
- **The list on Apple git 2.54.0** has 15 names: `GIT_ALTERNATE_OBJECT_DIRECTORIES`, `GIT_CONFIG`, `GIT_CONFIG_PARAMETERS`, `GIT_CONFIG_COUNT`, `GIT_OBJECT_DIRECTORY`, `GIT_DIR`, `GIT_WORK_TREE`, `GIT_IMPLICIT_WORK_TREE`, `GIT_GRAFT_FILE`, `GIT_INDEX_FILE`, `GIT_NO_REPLACE_OBJECTS`, `GIT_REPLACE_REF_BASE`, `GIT_PREFIX`, `GIT_SHALLOW_FILE`, `GIT_COMMON_DIR`. The command prints it outside a repository too.
- **What was observed for `GIT_GRAFT_FILE`,** the variable that names a grafts file outside the repository. In a repository with a history of 4 commits and no `info/grafts` file, `git rev-list --count <tip>` printed 4. With the variable set to a file that gives the tip no parents, it printed 1: git applied the graft. With the variable set for the calling process and removed from the child's environment, it printed 4 again. So the test for the file and this removal together leave git no grafts to apply.
- **`GIT_ALTERNATE_OBJECT_DIRECTORIES`.** The refusal above is unchanged: a clean that would run with that variable set is refused. brot reads the variable from its own environment for that test. Removing it from these children is in addition, and it changes no outcome.
- **Only these four tests.** Every other call keeps the `GitCli` rules as they are (below).

**Why these four establish the property.** With no shallow boundary, no grafts (no `info/grafts` file, and none that the environment names), replace objects switched off and the commit-graph switched off, the graph the walk follows is the history that the commit objects themselves record. The walk exiting 0 means that git found every commit, tree and blob of that history. With no alternates, every object git can find is in this repository's own object store. Each of the four is a test of one well-defined property, and the argument needs all four.

**What the argument takes as given.** One thing is not tested: that an object git finds is undamaged. The walk checks that an object exists, not that its content is undamaged.

Every test raises the one key `partial-clone`, and the refusal's message says which test failed. brot does not try to fetch or copy the missing objects.

**Symbolic refs** (`symbolic-ref`, not overridable). A branch or tracking ref that is itself a symbolic ref refuses at stage 4 and again at step 10b. Every ref transaction also uses the non-dereferencing form (`option no-deref`), so an old-value check that passes still deletes the named ref and never its referent.

**Backup refs** (FR-DEL-7, design addition for worktrees and local branches). Every branch or worktree HEAD that a clean removes is first pinned under `refs/brot/backup/<obj-id>/<k>` in the primary repository. `<k>` is 1 plus the highest number already used as `refs/brot/backup/<obj-id>/<number>` (`git for-each-ref`, read in stage 5). It is recorded in the `clean_claims` row in step 10a, so recovery knows which ref the attempt made. The ref is created only if absent: the `create` command of `git update-ref --stdin` fails when the ref exists, and that refuses with `BROT509` and releases. The ref name and its SHA go into the `clean` action's `detail`. brot never moves or deletes a backup ref in v1, so a second clean of a re-registered object never overwrites the first one's history. FR-DEL-7 names the ref `refs/brot/backup/<object-id>`; the per-attempt suffix is a departure (§9.7). brot never writes the bare FR-DEL-7 name, which would also collide with the `<obj-id>/` directory of refs.

A worktree also has **private refs**, which only that worktree sees and which git deletes with the worktree: everything under `refs/worktree/`, `refs/bisect/` and `refs/rewritten/`. Each private ref `refs/<rest>` is copied to `refs/brot/backup/<obj-id>/<k>.private/<rest>`, for example `refs/brot/backup/9/1.private/worktree/saved`. The copies cannot go under `<k>/`, because git does not allow a ref below another ref. brot lists the private refs with `git for-each-ref refs/worktree refs/bisect refs/rewritten`, run in the worktree, in stage 5 and again in step 10b.

**Ref transactions.** `GitBackupRefs`, `GitBranchDeleteLocal` and `GitTrackingRefDelete` send one transaction on stdin to `git update-ref --stdin`:

```
start
verify HEAD <sha>                                               # worktree only
verify refs/worktree/saved <value>                              # worktree only: one line per private ref
create refs/brot/backup/<obj-id>/<k> <sha>
create refs/brot/backup/<obj-id>/<k>.private/worktree/saved <value>   # worktree only: one line per private ref
option no-deref
delete refs/heads/<name> <sha>          # GitBranchDeleteLocal only: refused if the branch moved
prepare
commit
```

For a worktree, `<sha>` is the HEAD checked in stage 4 and re-checked in step 10b, and the transaction runs in the worktree, so `HEAD` and the private refs are that worktree's. These `verify` lines follow a symbolic ref on purpose: they check the commit. A moved branch, HEAD or private ref fails the transaction, which creates nothing and releases with `BROT509`. `option no-deref` applies to the one command that follows it, so it is written before each `delete` and each `verify` of a branch or tracking ref.

**Worktree removal** (`GitBackupRefs`, then `GitWorktreeRemove`; owner decision D-B). A worktree is cleaned when its work is finished or abandoned. Its commits are on the remote, or the caller has overridden `unpushed-commits` by name. So brot keeps no copy of the directory: it writes backup refs and lets git remove the worktree. Step 10c runs, in order:
1. **Backup refs.** The ref transaction above. It verifies that HEAD and every private ref still have the values of step 10b and creates their backup refs.
2. **Under `--force` only** (a cleared `dirty-tree` or `submodules`, §9.2): repeat step 10b in full for this object, the check and the walk, immediately before the command, because `--force` switches off git's own check of the working tree. A difference releases with `BROT509`. If the repeat no longer raises the refusal that selected `--force` (for example, another process has committed the modified files) and nothing else differs, brot drops `--force` and runs the plain command, so git's own check applies.
3. **Marker.** Write `effect_started_at` on the claim row (§9 step 10c).
4. **Remove.** `git -c status.showUntrackedFiles=all worktree remove [--force] <path>`. Without `--force`, git checks the working tree itself and refuses a modified or untracked file, including one created after step 10b. The `-c` setting makes that check see untracked files whatever the user's configuration says.
5. **Read the outcome from git's own records, not from the exit status.** After the command returns, or is stopped at its time limit, brot runs `git worktree list --porcelain`.
   - Git still lists the worktree: git refused before deleting anything (it exits 128), or it was stopped. Release with `BROT103` and git's message. After a stop at the time limit, the report says that files may already be deleted.
   - Git no longer lists it: the removal is past its point of no return, and step 10d marks the object `cleaned`. Git deletes the directory first and its administrative entry last, and it drops the entry even when it could not delete every file; it then exits non-zero. In that case the `clean` action records the directory that is left, the command exits with `BROT103` after step 10d, and the leftover is a plain directory that a person removes.

**What the plan shows for a worktree,** in `--dry-run` output and in the output of a real run, in every output format that carries more than IDs (`table`, `json`, `jsonl`):
- **The files git ignores,** from `git status --porcelain=v2 --ignored=matching --untracked-files=all` (the lines that start with `!`). A directory that an ignore pattern matches is one line ending in `/` and stands for everything under it; the full path set of step 6a is printed as for every type. The list is information only. It raises no refusal: ignored files are always deleted with the worktree (owner decision D-B).
- **The modified and untracked files,** from the other lines of the same command, when there are any. They are the evidence of the `dirty-tree` refusal, and they are exactly what a cleared `dirty-tree` deletes. A caller who names that override has seen this list; that is the owner's "explicitly abandoned" case.
- **The commits a submodule holds on no remote-tracking branch,** per submodule, from `git -C <submodule> rev-list --all --not --remotes`, when there are any. They are the evidence of the `submodule-unpushed-commits` refusal, and they are what clearing it abandons: git keeps a linked worktree's submodule repositories under the worktree's administrative entry and deletes them with it. A caller who names that override has seen this list.
- **The command that brings the worktree back:** `git worktree add <path> <branch>`, or for a detached HEAD `git worktree add --detach <path> refs/brot/backup/<obj-id>/<k>`. A private ref is put back with `git update-ref`, from its backup ref.

**What a worktree can hold, and what happens to it.** Every row has one disposition: a refusal, a backup ref, git's own check, a loss the owner accepted, or a residual listed in §9.6. The middle column was observed on Apple git 2.54.0 on 2026-11-14 in scratch repositories.

| What exists in or with the worktree | What plain `git worktree remove` does | What brot does |
|---|---|---|
| A modified tracked file, or an untracked file | refuses: `fatal: '<path>' contains modified or untracked files, use --force to delete it` (exit 128) | Refusal `dirty-tree` at stage 4 (FR-DEL-4). Git's own check is the backstop at effect time, so a file created after step 10b is still refused. Cleared by name, the key selects `--force` |
| A commit on the worktree's branch, pushed | keeps it | nothing is needed |
| A commit on the worktree's branch, not pushed, including one made after brot's check | keeps it: the branch still points at it after the removal | Refusal `unpushed-commits` at stage 4. A commit that lands later is not lost, because cleaning a worktree never deletes its branch |
| A detached HEAD at a commit that is on no ref | removes the worktree; the commit is then on no ref, and gone after `git gc --prune=now` | Refusal `unpushed-commits` at stage 4, and the HEAD backup ref, which is written in every case: a local tracking ref can be stale, so the backup ref is the guarantee. Owner-accepted loss (§9.6): a commit made on the detached HEAD after the backup ref is written |
| Private refs (`refs/worktree/*`, `refs/bisect/*`, `refs/rewritten/*`) | deletes them with the administrative entry | Each is copied under `refs/brot/backup/<obj-id>/<k>.private/` in the same transaction as the HEAD backup. Residual (§9.6): a private ref created after step 10b |
| The worktree's own reflog | deletes it with the administrative entry | Owner-accepted loss (§9.6). brot does not pin reflog entries |
| A paused rebase, merge, cherry-pick, revert or bisect, including a rebase autostash | with a clean tree, removes the worktree; the state and the autostash are gone | Refusal `operation-in-progress`, not overridable |
| Files git ignores (`.env`, build output, a local database) | deletes them silently and succeeds | Owner-accepted loss (§9.6): no refusal; the plan lists them. The first reviewer's round 1 finding about an ignored `.env` is declined by owner decision |
| A stash made in the worktree | keeps it (`refs/stash` is shared) | nothing is needed |
| A locked worktree | refuses (exit 128) | Refusal `locked`, not overridable |
| A linked worktree nested inside this one | refuses it as untracked content, unless an ignore pattern hides it | Step 6d denies a linked-worktree root below the root of any plan (`BROT505`), with git's check as a second line |
| Initialized submodules | refuses without `--force`; `--force` also switches off git's check for modified files | Refusal `submodules`. Cleared by name, the key selects `--force`, with step 10b repeated immediately before; the residual is in §9.6. A submodule that holds commits on no remote-tracking branch raises `submodule-unpushed-commits` as well, and the plan lists those commits |
| Index entries hidden from status (`skip-worktree` on a path that exists, `assume-unchanged`) | does not see them | Refusal `hidden-changes`, not overridable |
| A HEAD with no commit | — | Refusal `unborn-head`, not overridable |
| brot is killed while git is removing | git runs on to its end | The marker `effect_started_at`: recovery never releases the claim while git still lists the worktree (§8.3) |
| A file git cannot delete (for example inside a mode-0500 directory) | deletes what it can, drops the administrative entry, exits 255 | The outcome is read from `git worktree list` (item 5 above): `cleaned`, with the leftover directory reported |

Every other git behaviour this section relies on was observed the same day on the same git; `docs/reviews/2026-11-14-s9-resolution.md` lists the observations. Nothing was tried on Linux.

**Stale entry.** A worktree whose directory is gone but which git still lists (`git worktree list --porcelain` marks it `prunable`) is `gone`. Cleaning it drops the leftover administrative entry. The plan is the same two effects, with these differences:
- The path is a root that **must be absent**. Step 6a records that; step 10b checks it again, and so does brot immediately before `git worktree remove`. Anything at the path refuses with `BROT509`.
- The checks that read the directory have nothing to read: `git status`, the hidden index bits, the submodule working trees. The administrative entry still holds data, and git deletes all of it with the entry. So the check asks the entry: every row of the table below, in stage 4 and again in the step-10b repeat. The whole `partial-clone` rule applies as for a live worktree: the direct check, and the shallow, alternates and grafts tests, which read the repository and not the directory.
- The entry is the one whose `gitdir` file names `<path>/.git`. The ref transaction and `git for-each-ref` run with `-C <common-dir>/worktrees/<entry>`, where `HEAD` and the private refs are the entry's.
- `git worktree remove <path>` then drops the entry. If a directory that is not the worktree sits at the path, git itself refuses ("validation failed"). No key selects `--force` in this plan: git removes a stale entry without it (observed: exit 0, and the entry's `modules/` directory is deleted with it).

**What a stale entry still holds, and what happens to it.** `<entry>` is `<common-dir>/worktrees/<entry>`. Every row has one disposition, and every row is answered from the entry alone. The commands were run on Apple git 2.54.0 on 2026-11-14, in a scratch repository whose worktree directory had been removed by hand.

| Under the administrative entry | How brot reads it | What brot does |
|---|---|---|
| `HEAD` | `git rev-parse --verify --quiet HEAD`, run with `-C <entry>` | The HEAD backup ref, as for a live worktree. A HEAD with no commit refuses (`unborn-head`). The direct check walks it (`partial-clone`) |
| Private refs (`refs/worktree/*`, `refs/bisect/*`, `refs/rewritten/*`) | `git for-each-ref`, run with `-C <entry>` | Backup refs under `<k>.private/`, as for a live worktree. The direct check walks them |
| `index`, when it holds changes that are staged and not committed | `git --git-dir=<entry> diff-index --cached --name-status HEAD` prints one line per staged path (observed: `M a` and `A staged.txt`; nothing for an index that equals HEAD) | Refusal `dirty-tree`. The staged content exists only as objects that this index names, and no ref holds them once the entry is gone. The plan lists the staged paths. Cleared by name, the plain command runs and the staged content is abandoned |
| Submodule repositories under `modules/`, nested ones included | For each repository `<dir>`: `git --git-dir=<dir> --work-tree=<dir> rev-list --all --not --remotes`. The explicit `--work-tree` is needed: the repository's stored `core.worktree` points into the missing directory, and without the option the call exits 128 (`fatal: cannot chdir to …`). With it, the call printed the commit that was on no remote-tracking branch, for a submodule and for a submodule inside it | A commit printed raises `submodule-unpushed-commits`. It is raised alone here: `submodules` needs a working tree and is not raised. The plan lists the commits per repository. Cleared by name, the plain command runs and those commits are abandoned |
| The `index` of each of those submodule repositories, when it holds staged changes | `git --git-dir=<dir> --work-tree=<dir> diff-index --cached --name-status HEAD` (observed: `A staged_in_lib`) | Refusal `dirty-tree`, as for the entry's own index. The plan lists the paths with the repository they are in |
| An operation in progress, including a rebase autostash | the file tests of the `worktree` row of the type table, on the entry | Refusal `operation-in-progress`, not overridable |
| A lock (`locked`) | `git worktree list --porcelain` | Refusal `locked`, not overridable |
| The reflog (`logs/`) and every other file of the entry: `ORIG_HEAD`, `COMMIT_EDITMSG`, `commondir`, `gitdir`, and any file that no row above names. In a submodule repository: its reflogs, its configuration and its hooks | not read | Deleted with the entry. Owner-accepted loss, as for a live worktree (§9.6) |

- **Finding the submodule repositories.** brot walks `modules/` under the entry. A directory that holds a file named `HEAD` is a repository. brot runs both commands of the table on it and walks on only into its own `modules/` directory, where the repository of a nested submodule is. A directory without that file is part of a submodule's name, which can contain `/`, and is walked through.
- **No answer is a stop.** A command of this table that fails, a repository under `modules/` that git cannot read, and a file met on that walk outside any repository each stop the clean with `BROT103`. brot removes nothing that it could not classify.

No `git worktree prune` is ever run: it acts on every worktree in the repository (FR-DEL-6).

**Remote URLs.** At registration brot records two more fields in `locator_json`, outside the key:
- `fetch_url`, what `git ls-remote --get-url <remote>` prints;
- `push_url`, what `git remote get-url --push --all <remote>` prints, when it prints exactly one line.

Both commands apply the user's `insteadOf` and `pushInsteadOf` rewrites once, exactly as a fetch or a push by the remote's name does. Before a value is stored, credentials are removed: a password from any URL, and the user name too from an `http://` or `https://` URL, where it can be a token. A user name in an `ssh://` URL or an scp-style address (`alice@host:project.git`) is kept, because on an SSH server it can select the repository.

The `remote-url` check, at stage 4 and again at step 10b, requires exactly one push URL, and **exact string equality** of both current values, with credentials removed the same way, with the recorded ones. There is no normalization: another scheme, host spelling, port, user, path or `.git` suffix is another URL. So a `pushInsteadOf` rewrite that existed at registration passes, and one added or changed since refuses.

A row registered before P05 has neither field. It passes only when the current fetch and push values equal each other and the fetch value, stripped as §2 describes, equals the URL in the key. Registering the branch again records the two fields; a registration fills them only when they are absent.

**Remote-branch effects.** Every command addresses the remote by its name, so git applies the user's URL rewrites exactly once, the same way the two commands of "Remote URLs" did. Step 10b compared both effective URLs immediately before.
1. `GitFetchPinned` fetches the one ref into the one tracking ref and nothing else:
   `git -c fetch.prune=false -c fetch.pruneTags=false fetch --refmap= --no-tags --no-recurse-submodules --no-auto-maintenance --no-write-commit-graph --no-write-fetch-head <remote> +refs/heads/<name>:refs/remotes/<remote>/<name>`.
   `--refmap=` (empty) switches off the remote's configured `remote.<name>.fetch` mappings; the last three options stop the fetch from starting maintenance, writing a commit-graph and writing `FETCH_HEAD`.
   - The fetched SHA differs from the planned lease target: `BROT507`, release, report the new head.
   - Otherwise the direct check ("Partial clones …", above) walks the fetched SHA. If it fails or does not finish: `BROT504:partial-clone`, release. No backup ref is written, and nothing is deleted on the server or in this repository.
   - The remote ref does not exist (git reports "couldn't find remote ref"): the branch is already deleted on the server. If a tracking ref exists, the direct check walks its SHA first, with the same refusal; then one `git update-ref --stdin` transaction creates the backup ref at its SHA and deletes `refs/remotes/<remote>/<name>` at that SHA (`option no-deref`). The clean then finishes as `cleaned`, with `detail` `already-absent`; with no tracking ref there is nothing local to keep, and `detail` says so.
   - Any other fetch failure: `BROT102`, release.
2. `GitBackupRef` at the fetched SHA, which the direct check has walked.
3. The marker `effect_started_at` is written. Then `GitPushDeleteLeased` deletes the full ref name, so a same-named tag is never matched: `git push --force-with-lease=refs/heads/<name>:<sha> <remote> :refs/heads/<name>`. A refused lease, including a branch that vanished on the server after the fetch, is `BROT507`, release, report the new head. FR-DEL-7's literal command is `git push --delete … <remote> <name>`; this form is a departure (§9.7).
4. `GitTrackingRefDelete`. In an ordinary clone a push by name removes the tracking ref itself; a `--single-branch` clone keeps it. So brot reads whether `refs/remotes/<remote>/<name>` still exists and, only if it does, deletes it at `<sha>` in one `git update-ref --stdin` transaction (`option no-deref`). This is after the point of no return: a failure (the tracking ref moved) is recorded in `detail`, and the clean still finishes.

**`GitCli` rules** (every call, every type):
- It passes an argument vector with `-C <repo>`, never a shell.
- It removes the repository-selection variables `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_COMMON_DIR`, `GIT_OBJECT_DIRECTORY` and `GIT_NAMESPACE` from the child's environment. It does not remove `GIT_ALTERNATE_OBJECT_DIRECTORIES`, which would hide objects the repository relies on; a clean that would run with it set is refused instead (`partial-clone`, above). The four tests of "Partial clones …" remove more, for their own calls only ("The environment of the four tests", above).
- It sets `GIT_TERMINAL_PROMPT=0`, so git never waits for credentials, and `LC_ALL=C`, so messages that brot matches ("couldn't find remote ref") are stable.
- It passes `-c core.fsmonitor=false -c gc.auto=0 -c maintenance.auto=false`, so no call starts a daemon or background maintenance that outlives it.
- Read-only calls also set `GIT_OPTIONAL_LOCKS=0` (the `--no-optional-locks` global option), so `git status` never rewrites the index. Every local-only call (everything except `GitFetchPinned` and `GitPushDeleteLeased`) sets `GIT_NO_LAZY_FETCH=1`, so a partial clone never fetches objects behind brot's back; a call that then fails for a missing object gives `unknown` (in `evaluate`) or `BROT103`. The one exception is the direct check of "Partial clones …" (above): its failure is the `partial-clone` refusal.
- No child inherits the object's lock. The lock says that a brot process is working on the object, and nothing else; what a git child that outlives brot may still do is handled by the phase markers (§8.3, §9.6).
- Each child runs in its own process group and has a time limit: 120 s for every `git` and `gh` call, except `git worktree remove`, which gets 600 s because it deletes a whole tree. At the limit brot signals the whole group and waits for the child to be reaped before it does anything else. A network call that hits the limit is `BROT102`; a local one is `BROT103`.
- A call passes only on exit status 0 **and** the expected output. A non-zero exit is `BROT103`, never a pass: `git rev-list HEAD` on an unborn HEAD exits 128 with empty stdout. The one outcome that is not read from the exit status is that of `git worktree remove` (above).

**Modes.** File and directory modes (quarantine, trash, hard) apply only to `file` and `directory`, as D-4 scopes them (§9.5). T4 conflict C-4 asks for a worktree archive mode; it is out of scope (§15).

As built (P03 review, D1): absence is proven only inside an existing directory. `locate` for `file`, `directory`, and `worktree` returns unknown ("the containing directory <dir> is missing") when the path's parent directory does not exist, and `path-absent` evaluates `unknown` with the same reason; a real `gone` or `true` needs an existing parent without the entry.

### 6.3 Contract test suite

`pub fn assert_object_type_contract<T: ObjectType>(label: &str, make: impl Fn() -> T, fixtures: &TypeFixtures)` lives in core and is called once per built-in type from `crates/core/tests/object_types.rs`. It runs against recording fakes (`FakeFs`, `FakeGit`, `FakeForge`, `FakeCommand`). Each fake logs every call and panics on any call not in the test's allow-list.

| # | Property every implementation must hold |
|---|---|
| C1 | `canonicalize` is deterministic and idempotent: `canonicalize(canonicalize(x)) == canonicalize(x)`. Property-tested (`proptest`) over generated paths and URLs. |
| C2 | `canonicalize` and `locate` make no network call (the fake forge and `git fetch`/`push` panic). This supports FR-HOOK-7. |
| C3 | `evaluate` never returns `Err`. A port failure becomes `Unknown`, and `Unknown` never satisfies a blocker. |
| C4 | The footprint is exactly the plan's. **Renames,** all exclusive; this is the complete list: (1) capture: a root in `plan.roots` to its item path (`plan.captures`: root → `<area>/<machine_id>/<obj-id>/<n>/item/<basename>`); (2) move back: that item path to the root's original path; (3) the last step of a transfer: `<n>.incoming/` to `<n>/` in the central area. **Copied:** a transfer's copy of the item into `<n>.incoming/item/`. **Removed:** the payload at its item path (`hard`); the source of a verified transfer; a transfer copy that is abandoned; the `record.json` and `manifest.json` of an attempt directory that holds no item; brot-owned quarantine directories once empty; for `trash` only, the root itself. **Changed before a removal,** inside an attempt directory only: owner write and search permission added to a directory, and a user-immutable or user-append-only flag cleared (§9.5 "Deleting inside an attempt directory"). **Created:** the quarantine directories of §9.5, `area.json`, `record.json`, `manifest.json` and the item paths. **Git footprint** (`plan.git_admin`): the refs named in the plan (the backup refs, the branch or the one tracking ref), new objects written by `GitFetchPinned`, the worktree's directory and its administrative entry `<common-dir>/worktrees/<entry>/` (both removed by `git worktree remove`), and the `branch.<name>` config section. No other ref, file or config key changes, and no `FETCH_HEAD` is written. Every effect executed is in `plan.effects`, in order. The recording fakes check all of this, and the real-adapter run compares `git for-each-ref` and the file tree before and after. `object restore` and `quarantine purge` are not `execute`: their renames and removals are in §9.5 and are checked by P05-TS05 and P05-TS29. |
| C5 | `plan_clean` is pure with respect to mutation: running it twice yields equal plans, records no mutating fake call, and makes only read-only git calls with `GIT_OPTIONAL_LOCKS=0` and `GIT_NO_LAZY_FETCH=1`. `--dry-run` prints exactly that plan (FR-DEL-5), with the quarantine `<n>` shown as a placeholder (§9.3). |
| C6 | `check` returning `Refuse` stops `object clean` unless an override names that refusal's key and the key is overridable (§9.2); the deny list stops it even then. This is asserted through the core clean service with each type plugged in. |
| C7 | After a successful `execute`, the type's postcondition holds. `file`, `directory`, `worktree`, local `branch`: `locate` returns `Gone`. Remote `branch`: the push or the fetch reported the remote ref absent, and the local tracking ref is absent (removed by the push, or by `GitTrackingRefDelete` where the push left it, so `locate` returns `Unknown`, as §2 defines) or, when that delete failed, moved past the leased commit and recorded in `detail`. `pr`: its state is closed or merged; `locate` still reports that it exists. `cloud`, `custom`: unchanged (`Unknown`). |
| C8 | A type that declares a condition in `conditions()` evaluates it, and never evaluates one it did not declare. |
| C9 | `check` and `execute` agree. On an unchanged fixture where `check` passes, `execute` succeeds. One refusal belongs to `execute` alone, because `check` makes no network call (C5): for a remote branch with no tracking ref, the direct check of §6.2 has nothing to walk before the pinned fetch, so `execute` can refuse in step 10c with `BROT504:partial-clone` where `check` passed. For every overridable refusal key, `execute` with the effect variant that key selects (§9.2) succeeds; `submodule-unpushed-commits` selects none and is cleared together with `submodules`; in the stale-entry plan it is raised alone and no key selects `--force`. Fixtures include a dirty tree and a submodule (each removed with `--force` once its key is cleared), a submodule with a commit on no remote-tracking branch (removed once both keys are cleared), a stale entry with staged changes in its index and a stale entry with such a submodule commit (each removed without `--force` once its one key is cleared), a locked worktree (refused), a branch pushed without an upstream, and a remote branch already deleted on the server. |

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

1. **Compute in memory.** For each object in scope: re-evaluate blockers, check session liveness (§10.4), run `locate`, and call `derive_status`. Existence reconciliation follows §2: only `active`, `blocked` and `ready` objects become `gone`; a missing `keep`, `quarantined`, `cleaning` or `cleaned` object is reported and never changed to `gone`. A path object whose containing directory is missing (an unmounted volume, a moved tree) is `unknown`, not `gone`, as in §9 step 2b. A remote branch whose local clone is gone is `unknown`, not `gone`: its existence is on the remote.
2. **Report.** For each object: stored status, computed status, what changed and why, and whether a fix is recommended.
3. **Write only with `--fix`.** A report-only run appends exactly one `doctor` action and writes nothing else (FR-STAT-9). It never migrates: a schema-behind database is reported, and `--fix` migrates (§4).
4. **Sections beyond objects:**
   - attribution per harness, which checks whether recent agent-shell registrations arrived `unattributed` (FR-HOOK-5a, T4 DG-06);
   - hooks per harness: installed, trusted or approved, and last event seen, from `hook_events` and harness config (FR-HOOK-9; how trust is read per harness is in §10.5);
   - objects in `cleaning`, and quarantine rows in `held`, recovered by the rules below;
   - what is left for a person: a row's `source_left_path`, and a brot-owned quarantine directory that is not empty and that no live row needs (§9.6);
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

**Claim recovery (`doctor --fix`).** Recovery never guesses and never acts on a live operation. It decides from the **phase markers** in the database (§3.2), each of which is committed before the step it permits, and it reads a quarantine directory only after the identity check of §9.5. No rule below concludes anything from the mere presence or absence of a path.

- **Lock first.** For each object, `doctor --fix` takes the object's lock (`<db-dir>/locks/obj_<id>.lock`, §9 step 10a) with `File::try_lock`. Only brot processes hold that lock, so it is free exactly when no brot process is working on the object. If it is held, a clean, restore or purge is running: report it and change nothing. A claim group (step 10a) is recovered as one, through its leader and under the leader's lock; a member's own claim row is never recovered alone.
- **Terms.** "Release" is §9's release path: every member of the claim group back to its prior status, re-derived, the claim rows deleted. "Finish" writes the final status, appends a `clean` action with `detail` `{"outcome":"recovered"}`, and deletes the claim rows. "Move back" is the exclusive rename of step 10c from the item path to the original path. Every recovery appends one `doctor-fix` action.
- **Evidence.** "Evidence unavailable" means the identity check failed: the row's area is missing or holds another area ID, or the attempt directory holds another token. The row is then reported and nothing changes; a later run recovers it if the volume comes back.
- **Every state ends.** Each row of the tables below ends the claim or the row, or names the commands that do. The last resort is `--assume-lost`, below.

**Missing rows.** A claim row exists exactly while its object is `cleaning` (§3.2), so these come only from an outside edit or from step 10d's `BROT508`:

| State | `--fix` |
|---|---|
| `cleaning`, claim row missing, `pending` row present | apply the capture table below with the row. Where it says "release", there is no prior status: end as `active` with `needs_validation` set, reason `cleaning without a claim row` |
| `cleaning`, claim row present, `pending` row missing (a `quarantine` or `hard` claim) | nothing records where the item went: end as `active` with `needs_validation` set, reason `claim without its quarantine row`. Report every attempt directory under `<area>/<machine_id>/<obj-id>/` of both areas; they are never deleted |
| `cleaning`, both missing | end as `active` with `needs_validation` set, reason `cleaning without a claim row` |

`needs_validation` means no clean can run until an `agent` or `human` caller validates the object (stage 3, FR-OBJ-5b).

**Captures** (`quarantine` and `hard` claims; the claim and its `pending` row present). One row per phase:

| Phase recorded on the `pending` row | What it means | `--fix` |
|---|---|---|
| no `capture_started_at` | the capture rename was never attempted | row `abandoned`; release. No path is read |
| `capture_started_at`, no `verified_at` | the rename may have run; the item was not verified | Evidence unavailable: no change. The item is in the row's attempt directory: move back; row `abandoned`; release. If the move back fails (the original path is occupied, its parent is gone, an I/O error): no change, both paths reported; ended by `object restore` once the path is usable, by a later `--fix`, or by `--assume-lost`. The item is not in the attempt directory, or that directory is absent in an available area: nothing of the item is in quarantine; row `abandoned`; release |
| `verified_at`, no `destroy_started_at` | the item was captured and verified; step 10d did not commit | row `held` with `moved_at`; finish as `quarantined`. For a `hard` claim the report says the deletion did not start and the item is kept |
| `destroy_started_at` | a `hard` deletion was started | Evidence unavailable: no change. Otherwise delete what is left of the payload, then the record and the directories, as `quarantine purge` does; row `purged`; finish as `cleaned`, whatever now exists at the original path. If the deletion fails again: finish as `quarantined` with the row `held`, as step 10c does |

**Other claims.** The marker is `clean_claims.effect_started_at` (§9 step 10c).

| Claim | Recorded evidence | `--fix` |
|---|---|---|
| `worktree`, including the stale-entry plan | no `effect_started_at` | `git worktree remove` was never started: release. Backup refs the attempt wrote stay; they are immutable and harmless |
| | `effect_started_at`; git no longer lists the worktree (`git worktree list --porcelain`) | the removal passed its point of no return: finish as `cleaned`. A directory still at the path is reported as left over |
| | `effect_started_at`; git still lists the worktree | **not released.** A `git worktree remove` child that outlived brot may still be running, and releasing would let another caller pin an object that is about to be deleted. Reported with the marker's time; no change. Ended by a later `--fix` once git no longer lists the worktree, or by `--assume-lost` |
| `trash` | no `effect_started_at` | release |
| | `effect_started_at`; `locate` returns `Gone` | finish as `cleaned` |
| | `effect_started_at`; otherwise | the call did not finish, or the path was created again since: end as `active` with `needs_validation` set, reason `trash was started` |
| local `branch` | the claim's `backup_ref` exists | the ref transaction committed (only that transaction creates this ref): finish as `cleaned`, whatever `refs/heads/<name>` is now |
| | no such ref | the transaction did not commit (it is atomic): release |
| remote `branch` | no `effect_started_at` | the push was never started: release |
| | `effect_started_at`; the tracking ref is absent | the push deleted the branch and git removed the tracking ref with it, or the branch was already absent: finish as `cleaned` |
| | `effect_started_at` older than 120 s, the time limit of the push (§6.2); the tracking ref is present | release; the next clean fetches again and finishes an already-deleted branch as `cleaned` (§6.2) |
| | `effect_started_at` younger than that; the tracking ref is present | not released yet: a `git push` that outlived brot may still be running. Reported, with the time after which a `--fix` releases it; no change. Ended by that later `--fix`, or by `--assume-lost` |
| a local `branch` claim; a `worktree` or remote `branch` claim with `effect_started_at` | the repository cannot be read: its directory is missing or unreadable, or `git` fails in it | the rows above for these claims read their evidence in the repository, so they cannot be applied. Reported; no change. A later `--fix` recovers the claim if the repository comes back; otherwise ended by `--assume-lost`. A worktree or remote-branch claim without `effect_started_at` needs no repository: it is released as its row above says |
| `pr`, `custom` | — | release; the next clean reads the PR state and only marks a closed PR |

**Rows in `held`** (an interrupted purge, restore or transfer; the lock rule applies). One row per phase:

| Phase recorded on the `held` row | What it means | `--fix` |
|---|---|---|
| no marker below; the item is in its attempt directory | a normal quarantined item | no change |
| no marker below; evidence unavailable | the area cannot be identified | reported; no change; ended by `--assume-lost` |
| no marker below; the item is not in its attempt directory (available area) | the item is missing and no recorded step explains it | reported prominently; no change. The object stays `quarantined` and is never made `active` here; ended by `--assume-lost` |
| `destroy_started_at` | a purge, or a `hard` deletion that step 10d ended as `held`, was started | Evidence unavailable: no change. Otherwise finish the deletion (§9.5); row `purged`; object `cleaned` unless a registration arrived after `moved_at` (§3.4 revival); `purge` action. If the deletion fails again, the row stays `held` and is reported; every `quarantine purge` retries it |
| `restore_started_at`, no `restore_publish_started_at` | a restore was started. A cross-volume restore has not published anything yet | Evidence unavailable: no change. First remove a `<n>.restoring/` staging directory that is the row's. Then: the item is in its attempt directory: nothing was restored; clear `restore_started_at`; the row stays `held`. The item is not there: the same-volume rename completed; row `restored` with `closed_at`, object `active` re-derived, `restore` action |
| `restore_publish_started_at` | a cross-volume restore verified its staging copy and was about to publish it | The staging directory cannot be found, or is not the row's: no change; ended by `--assume-lost`. It holds the item: nothing was published; abandon in the order §9.5 gives (clear this marker first, then remove the staging directory, then clear `restore_started_at`); the row stays `held`. It holds no item: the publish completed, because brot removes the item from a staging directory only by that rename; close as step R8 does (row `restored`, object `active`, `restore` action); nothing more is deleted, and the central attempt directory, when it still exists, is recorded in `source_left_path` |
| `transfer_started_at`, no `source_delete_started_at` ("transfer started") | a copy to the central area was started; the source was not touched | The beside-item copy is the item. Remove the central copy (`<n>.incoming/` or `<n>/`) when it is the row's; a central directory that is not the row's is left and reported. Clear `transfer_started_at`, `transfer_area_id` and `manifest_sha256`; a `clean` action with outcome `transfer-abandoned`. The row stays `held` where the capture put it |
| `source_delete_started_at` ("source deletion started") | the central copy was complete, flushed and verified before this marker; the source may be partly deleted | The central copy is the item. It is not the row's, or the central area is unavailable: no change; ended by `--assume-lost`. Otherwise close as step T11 does; nothing more is deleted, and the source attempt directory, unless it is known to be gone, is recorded in `source_left_path` |

Recovery never continues a source deletion (T10, R7): after a kill the values recorded in T4 are gone, so the per-entry comparison that guards each `unlinkat` cannot be repeated. What is left is reported for a person.

**Empty directories.** Every `doctor --fix` run applies §9.5 "Empty directories" to the two places a row of this registry, in any state, can have used: the area its item path names, and the beside-item area of its original path's parent. That covers what a crash left after a restore, purge or transfer had committed, and an attempt directory made for a capture that never ran. A brot-owned directory that is not empty and that no `pending` or `held` row needs is reported and never deleted.

**`brot doctor --fix --assume-lost <id> --reason <text>`** ends what normal recovery reports and cannot end. The rule is stated once, here: it applies exactly when normal recovery (a plain `doctor --fix`), run under the same lock, reports the object under a row of the recovery tables above ("Missing rows", "Captures", "Other claims", "Rows in `held`") and changes nothing. For any other object it refuses with `BROT503`, exit 5 ("normal recovery applies"). Recovery does not report a healthy quarantined item, so the command cannot orphan one. The rule decides. In the tables above it holds for these nine states today:
- a `pending` or `held` row whose evidence is unavailable (the volume or the area is gone for good);
- a `held` row whose item is missing with no marker that explains it;
- a capture that cannot be moved back (the original path stays occupied or unusable);
- a started deletion whose remainder cannot be deleted;
- a worktree claim whose removal was started while git still lists the worktree. The caller asserts that no `git worktree remove` process is still running;
- a local-branch claim, or a worktree or remote-branch claim whose effect was started, whose repository cannot be read;
- a remote-branch claim whose push was started less than 120 s ago while the tracking ref is still present. The caller asserts that no `git push` is still running;
- a cross-volume restore past `restore_publish_started_at` whose staging directory cannot be found or is not the row's;
- a transfer past `source_delete_started_at` whose central copy is not the row's, or whose central area is unavailable.

Rules:
- Callers: `agent` or `human` only; others get `BROT402`, exit 4. `--reason` is required (`BROT201`, exit 2). The lock rule applies (`BROT508`). For a claim group it is given the leader's ID; given another member, it refuses with `BROT503` and names the leader.
- In one transaction: the live row to `abandoned`; the group's claim rows deleted; each member's status from `locate` (for a path object, on its original path): present, `active` with `needs_validation`; absent or unknown, `gone`, reason `assumed lost: <reason>`. This is the one place where an unknown existence ends as `gone`, because the caller has declared the thing lost. A `doctor-fix` action records `{"assume_lost":true}`, the caller, the reason and the item path.
- It never deletes or moves a file. An item left in a brot-owned directory is named in the output, and is reported by later `doctor` runs until a person moves or deletes it; its `record.json` says where it came from.

---

## 9. Safe deletion pipeline (FR-DEL)

```
brot object clean <id>… [--mode quarantine|trash|hard] [--dry-run]
                        [--force | --force-agent] [--override <key>]… [--reason <text>]
                        [--yes] [--fail-fast]
```

Each object goes through every stage on its own. With one ID, the command exits with that object's code from the table below. With several, it continues past a failed object and exits 1 if any failed (R6.3); `--fail-fast` stops at the first failure and exits with that object's code.

This is revision 3 (2026-11-14), written after three review rounds of P05-T00 and the owner decisions of that day. `docs/reviews/2026-11-14-s9-resolution.md` maps every review finding to the text that answers it.

**Identifiers.**
- `<obj-id>`: the object's rowid without the `obj_` prefix. For `obj_9`: `refs/brot/backup/9/1`, `<db-dir>/locks/obj_9.lock`.
- `<db-dir>`: the directory that holds the database file (the default one, or the one `BROT_DB` names), taken from the database path after `realpath` with the final component followed. A database reached through a symlink therefore has one `<db-dir>`: one set of locks and one central quarantine area. `migrate.lock`, the locks and the central quarantine area live there (§13). As built, `migrate.lock` and `backups/` sit beside the path as it was given; P05 resolves the path for them too.
- `<machine_id>`: the database's `meta.machine_id` (§3.2). It names the registry, so two databases never share a quarantine directory.
- `<uid>`: the numeric ID of the user who runs brot.
- `<n>`: the `quarantine_items.id` of the row that step 10a writes; it names the attempt directory. `<k>`: the number of a backup-ref attempt (§6.2), unrelated to `<n>`.

**Numbering.** Stages are numbered 1–10. A step inside a stage is the stage number plus a letter (`6d`, `10c`). Every reference in this document uses that form. The transfer of §9.5 runs between steps 10d and 10e and has no letter of its own.

**Release.** Several stages below end with "release". Release is one path, defined under stage 10, that ends a claim without cleaning.

### 9.0 Threat model and owner decisions

**Threat model (owner decision D-A).**
- **In scope.** brot must stay safe, and every state it leaves must have a command that ends it, under:
  - a crash or a kill of brot at any point, including SIGKILL;
  - several brot processes at once, against one database or several (`BROT_DB`);
  - ordinary concurrent work by other tools and agents: commits, file writes, configuration that already exists (extra fetch mappings, URL rewrites, partial clones, sparse checkouts), bind mounts, symlinked directories, paused rebases.
- **What is promised.** Between brot's own processes: exclusion, through the per-object lock and the claim transaction of step 10a. Against other programs, which brot cannot lock out: **detection at defined points** (steps 6a and 10b, the verification after a capture, the checks of the copy stage) and **effects that can be undone where the platform allows** (quarantine, backup refs).
- **Out of scope.** A program that deliberately races brot's checks, for example by swapping a branch for a symbolic ref of the same commit in the milliseconds before brot acts; and a hostile local user, who can edit the config and the database directly (D-5). Where one flag hardens against such a race, the design takes it (`option no-deref`).
- **Limits.** A limit is closed when a small change closes it. §9.6 lists what remains.

**Owner decisions of 2026-11-14.** They are final; a reviewer treats them as given, not as findings.

| ID | Decision | Where |
|---|---|---|
| D-A | The threat model above | §9.6 |
| D-B | A worktree is deleted, not quarantined: `git worktree remove` after the checks. It is cleaned only when its work is finished or abandoned, and its commits are on the remote. Accepted losses: the files git ignores, the worktree's own reflog, a commit made on a detached HEAD after the backup ref was written | §6.2, §9.6 |
| D-C | A cross-volume quarantine is a copy, then verify, then delete, as FR-DEL-14 says | §9.5 |
| D-D | An override clears only the refusals it names; eight keys are never overridable; `--force-agent` requires `--reason`, a human `--force` does not | §9.2 |
| D-E | Every quarantined item has a record file beside it that shows where it came from | §9.5 |

### 9.1 Stages

| # | Stage | May write | Fails with |
|---|---|---|---|
| 1 | **Resolve.** The ID must be a registered object (FR-DEL-6). Its stored status must be `active`, `blocked` or `ready`, or it must be a `gone` worktree that git still lists (the stale-entry plan, §6.2); §9.4 gives the refusal for every other status. | nothing | Not registered: `BROT301`, exit 3. `cleaning`: `BROT508`, exit 5. `keep`, `quarantined`, `cleaned`, `gone`: `BROT503`, exit 5 |
| 2 | **Fresh status (FR-OBJ-4c),** steps 2a–2g below. If the derived status differs from the stored one, write the correction and refuse. | the correction (2g), and blocker state changes; nothing under `--dry-run` | Locator form changed: `BROT509`, exit 5. Stale or unconfirmable status: `BROT502`, exit 5 |
| 3 | **Cleanable?** No unresolved blocker (FR-OBJ-7c), not `needs_validation` (FR-OBJ-5b), not `keep`. | nothing | `BROT503`, exit 5 |
| 4 | **Type check** (FR-DEL-4). Acts on the `ObjectType::check` result computed once in step 2e. Each refusal carries a refusal key (§9.2). An overridable refusal does not stop the run here: it is collected and decided in stage 7. | nothing | A non-overridable key: `BROT504`, exit 5, at once, listing every key found |
| 5 | **Plan.** `plan_clean` produces the effects, the roots, the destinations brot will create, the git footprint (§6.3 C4), the backup ref names, and the lease target (§6.2). For a worktree it also lists the files the removal deletes that are not in a commit: ignored files always, modified and untracked files when there are any (§6.2). | nothing | The underlying code, exit 1: `BROT101` (I/O), `BROT102` (network, PR state only), `BROT103` (external tool) |
| 6 | **Sanity pass** (FR-DEL-1–3a), steps 6a–6e below. | nothing | Deny list, mount point, unreadable mount table, nested linked worktree, brot-owned path: `BROT505`, exit 5 (never overridable). Escaping symlink: `BROT506` (overridable), collected for stage 7 like a stage-4 refusal. Registered object inside the set: `BROT503`, exit 5; one in `cleaning`: `BROT508`, exit 5 |
| 7 | **Override gate (FR-DEL-9),** §9.2. Clears each collected refusal whose key an `--override` names; stops on the rest. | nothing (the override is persisted in step 10a) | An uncleared collected refusal: its code (`BROT504` or `BROT506`), exit 5, listing every uncleared key. `--force` without a TTY or from a non-human caller: `BROT402`, exit 4. A bad flag combination, including `--force-agent` without `--reason`: `BROT201`, exit 2 |
| 8 | **Dry run** stops here (FR-DEL-5, R8.6) and prints the plan, the full path set, every collected refusal with its key, and which given `--override` keys clear which refusal. Under `--dry-run`, stage 7 does not stop on an uncleared refusal; stage 8 reports it. It never prompts. Read-only rules for the whole run are in §9.3. | nothing | Schema behind the binary: `BROT501`, exit 5. An uncleared collected refusal: its code, exit 5. A plan that would proceed exits 0 |
| 9 | **Confirm (R8.1).** When stdin is a TTY, a stderr prompt lists the plan; `--yes` skips it. With no TTY there is no prompt (FR-DEL-8, D-3). If a harness gives an agent shell a TTY (V9), the T4 skill passes `--yes`, which supplies consent and overrides nothing. | nothing | `--no-input` without `--yes`, a declined prompt, or an empty answer: `BROT205`, exit 2 |
| 10 | **Lock, claim, verify, execute, finish,** steps 10a–10e below. | the claim (10a); the phase markers of step 10c; the result (10d), or a release; then, for an item quarantined outside the central area, the markers and the outcome of the transfer (§9.5) | Lock held or claim refused: `BROT508`, exit 5. Anything changed since stage 6: `BROT509`, exit 5. Effect: its own code (step 10c) |

`depends_on` links (FR-OBJ-6) are informational and no stage consults them. To make one object wait for another, add an `object-cleaned` blocker.

**Network (NFR-2).** Only these steps may use the network: blocker evaluation in step 2c (`gh` for `pr-merged-or-closed`), the PR state read in stage 5 (`gh pr view`), and the effects in step 10c (`git fetch`, `git push`, `gh pr close`). Every other step, and `canonicalize` and `locate` everywhere (C2), is local; local git calls set `GIT_NO_LAZY_FETCH=1` (§6.2), so a partial clone cannot reach the network through them.

**Stage 2 steps.**
- **2a. Locator form.** Re-run `canonicalize` on the stored locator. A different `locator_key` (for example, a parent directory replaced by a symlink) refuses with `BROT509` and writes nothing. A remote branch's key holds the remote's URL, so a `git remote set-url` since registration is caught here. A `gone` worktree's directory is expected to be absent: its parent is resolved and its final component compared as stored.
- **2b. Existence.** Run `locate`. `Gone` gives the fresh status `gone`. For `file`, `directory` and `worktree`, a missing *containing* directory (the parent; an unmounted volume, a moved tree) reads as `unknown`, not `gone`: the clean refuses with `BROT502` and writes nothing. `doctor` applies the same rule (§8.3 step 1). A stored `gone` worktree that `locate` finds present again is corrected to `active` with `needs_validation` set (it came back without a registration) and refused with `BROT502`.
- **2c. Blockers.** Re-evaluate every `checked` blocker that is `open` or `satisfied`, through the owning type's `evaluate`. A `satisfied` blocker that now evaluates false reopens (state `open`). `resolved` blockers (marked by `blocker resolve`) are not re-evaluated. Under `--dry-run`, a blocker whose evaluation would run a `CommandPort` check command is not evaluated and prints as `not evaluated`.
- **2d. Validation.** Recompute `needs_validation` (§3.4).
- **2e. Type check.** Run `ObjectType::check` once; stage 4 acts on this result. The correction is one-directional: a stored `ready` whose check now refuses has the fresh status `active` (FR-OBJ-4c). A passing check never moves `active` to `ready` here; that is `doctor`'s job (§8.3). So a first clean of an `active` object with passing checks is not refused at stage 2.
- **2f. Liveness.** Check the liveness of the object's sessions (§10.4) and show `orphaned` in the plan. It does not affect cleanability; only `doctor --fix` writes the flag.
- **2g. Compare.** Call `derive_status` with these facts. If the status differs from the stored one, write in one `BEGIN IMMEDIATE` transaction: the new status and reason, the blocker state changes (each with a `blocker-evaluate` action, FR-STAT-8), and an `update` action with `detail` `{"source":"clean-stage-2","from":…,"to":…}`; then refuse with `BROT502`. If only blocker states changed, they are written in their own short transaction and the pipeline continues. Under `--dry-run` all of this is reported, not written.

**Stage 6 steps, the sanity pass** (FR-DEL-1–3a). It works over every root of the plan. The deny list applies to *deletion sources*: the paths an effect removes or moves away. The destinations brot creates (the quarantine item path) are brot-owned creations, not deletion sources. Nor is what git itself removes inside the repository when it removes a worktree: the administrative entry `<common-dir>/worktrees/<entry>/` belongs to the plan's git footprint (§6.3 C4), although it lies inside a primary repository's git directory.
- **6a. Expand and record.** Open each root's parent directory and record the root's identity `(st_dev, st_ino, file type)` from `fstatat` without following symlinks (plus, on Linux, its mount ID from `statx` `STATX_MNT_ID`), and the parent's identity too. Walk the root without following symlinks (`openat` with `O_NOFOLLOW`, relative to the open parent) and record the **walk manifest**: every entry's relative path, type, size, mtime, ctime and inode, plus each symlink's target text. This path set is the "full resolved set" that `--dry-run` prints. A root that the plan requires to be absent (the stale-entry plan, §6.2) is not walked: step 6a records that `fstatat` finds nothing there.
- **6b. Symlinks.** Resolve every symlink's target. A target outside the root's tree is flagged; a recursive delete containing a flagged link refuses with `BROT506` (key `BROT506:escaping-symlink`).
- **6c. Mount points.** brot reads the mount table: `/proc/self/mountinfo` on Linux, `getmntinfo` (the `statfs` mount names) on macOS. The root, and every entry in the walk, files included (a single file can be a bind mount), must not be a mount point by the table, must have the root's `st_dev`, and on Linux must have the root's mount ID. Any of these failing refuses with `BROT505`, and the walk never descends across a mount; this catches a same-device bind mount, which `st_dev` alone misses. If the mount table cannot be read, a recursive effect refuses with `BROT505`. The same test runs again during every traversal that deletes or copies (`hard`, purge, the copy stage). This is a deny-list-class refusal: no override clears it.
- **6d. Deny list.** Every deletion source is matched, as walked and as its `realpath`, against both forms of every entry: the written form (after `~` and `$HOME` expansion) and the **fully resolved** form (`realpath`, final component included), so `/etc` also matches `/private/etc` on macOS and a symlinked `~/.ssh` matches through its target. Object locators keep their own rule (§2: the final component not followed); deny entries do not use it. A source matches an exact entry when it equals it, and a prefix entry when it equals it or lies under it. The effective list:
   - exact entries: `/`, `$HOME`;
   - every primary repository root in the set (a directory whose `.git` is a directory), and every path inside a primary repository's git directory;
   - every linked-worktree root **below the root** of any plan, worktree plans included, so a nested worktree is never deleted with its container; and a `file`/`directory` object that is itself a linked worktree: a linked worktree is cleaned only as a `worktree` object, through its type check (FR-DEL-3a, FR-DEL-4). A linked-worktree root is a directory whose `.git` is a file naming a git directory that holds a `commondir` file. A submodule's git directory holds none, so a submodule is not one;
   - the default prefixes of FR-DEL-3a, plus every `deny.prefixes` entry;
   - `brot`'s data dir (`$XDG_DATA_HOME/brot/`), the resolved database path (`BROT_DB` or the default) with its `-wal` and `-shm` files, and the `<db-dir>/backups/`, `<db-dir>/locks/` and `<db-dir>/quarantine/` directories;
   - the config files: `$XDG_CONFIG_HOME/brot/`, each `$XDG_CONFIG_DIRS/brot/brot_config.toml`, the `BROT_CONFIG` file when set, and every project `.brot/` directory;
   - every directory named `.brot-quarantine-<digits>` (a beside-item quarantine area of any user, §9.5);
   - every `deny.paths` entry.

   Inside the quarantine areas brot removes only entries that the database records, in the operations §9.7 lists under FR-DEL-3a; that is a rule of the list, not an override. No flag or environment variable overrides the deny list (FR-DEL-3, D-15). The effective list is the built-in list, plus every `deny.paths`/`deny.prefixes` entry from every layer, minus the exact entries named in `deny.unprotect` in the **user or system** config file; a project config can only add (§13). `deny.unprotect` takes exact paths only. Unprotecting a primary repository root also unprotects the paths inside its git directory, so the one-path edit works: `unprotect = ["/Users/s/c/old-clone"]` to clean an agent's clone.
- **6e. Registered objects inside the set.** Find every other live registered object that lies inside the set:
   - a `file`, `directory` or `worktree` object, matched by identity as well as by path: it is located, and it is inside the set when its `(st_dev, st_ino)` is in the walk manifest or its canonical path lies under a root. So a child registered under another spelling (case, an earlier typed name) is still found;
   - a `worktree` or `branch` object whose repository (its common git directory) lies under a root, wherever the worktree itself is.

   Then:
   - A child that is not `cleaned` or `gone` refuses with `BROT503`, named: clean the children first (FR-OBJ-7c, §2 `keep`). A `gone` child that `locate` finds present again refuses the same way. A child in `cleaning` refuses with `BROT508`. No override clears any of these.
   - Exception 1: a `quarantined` child passes when all three hold: its item lies outside the plan's roots; `locate` on its original path returns `Gone`; no registration or blocker on it is newer than its row's `moved_at`. Otherwise `BROT503`: its path exists again, or something new was recorded about it.
   - Exception 2: an object of **another type at the same path** as the root (a `directory` and a `worktree` object for one directory, registered before P05) passes when it is not `keep`, not `quarantined`, has no open blocker and is not `needs_validation`. It joins the claim of step 10a and ends with this clean. Otherwise `BROT503`.

**Stage 10 steps.**
- **10a. Lock and claim.** Take an exclusive advisory lock on `<db-dir>/locks/obj_<id>.lock` with `File::try_lock` (the safe std API already used for `migrate.lock`, §4). If another process holds it, refuse with `BROT508`. Only the brot process holds the lock; no child process inherits it. Then, in one `BEGIN IMMEDIATE` transaction:
  1. Re-read the facts that stage 3 and step 6e approved: stored status, unresolved blockers, `needs_validation`, `keep`, the **set** of registered objects under the roots with their statuses, and the three conditions of exception 1 for each child that passed it. Refuse with `BROT508` if any changed, including an object registered under the roots since step 6e.
  2. Refuse with `BROT508` if another `cleaning` object's locator path equals, contains, or lies under any root of this plan, or if a `held` row whose restore has started (`restore_started_at`, §9.5) has its original path under a root. This reserves overlapping resources atomically.
  3. Write, for the object and for every same-path object that exception 2 let through (the **claim group**): the status `cleaning` and a `clean_claims` row (§3.2, migration 4) with the prior status and reason, the calling session, the mode, the planned backup ref, the time, and `leader_id`, the ID of the object named on the command line. Every member is then `cleaning`, so a writer on any of them gets `BROT508` (§9.4). Also write any `override` action (§9.2) and, for `quarantine` and `hard`, a `quarantine_items` row in state `pending` with the original path, the planned item path, method `rename`, and a fresh random `attempt_token` (§9.5). The partial unique index `quarantine_items_one_live` refuses a second live row for the object (`BROT508`).
- **10b. Verify.** Re-run the stage-4 `check` (for a remote branch this reads both effective URLs again, §6.2; a URL changed since stage 4 refuses here with `BROT509`), re-walk every root, and compare the full path set and every walk-manifest field from step 6a, directories included. A root that must be absent is checked with `fstatat` again. A check result with a refusal key that stage 7 did not clear, or any difference in the walk (a new, missing, replaced or modified entry), refuses with `BROT509` and releases.
- **10c. Execute.** Run the plan's effects in order (C4). Each effect has a point of no return. Before it, a failure releases (moving a captured item back first, below). After it, the clean finishes in step 10d. An effect that can destroy something first writes a **phase marker**, in its own short transaction, so recovery after a kill reads what was started from the database and never infers it from which paths exist (§8.3). Effect failures keep their domain codes: `BROT101` (I/O), `BROT102` (network), `BROT103` (external tool, including a `git` non-zero exit), `BROT401` (`gh` not authenticated), `BROT504:partial-clone` (the direct check on a remote branch's fetched tip, §6.2), `BROT507` (lease refused), all exit 1 except `BROT401` (exit 4), and `BROT504` and `BROT507` (exit 5).

  | Effect | Marker written before it | Point of no return | Before it | After it |
  |---|---|---|---|---|
  | `Quarantine` (§9.5) | `capture_started_at`, before the capture rename | `verified_at` is committed (the rename succeeded and the identity and walk manifest matched) | nothing moved: release, the row becomes `abandoned`. Moved but not verified, or verification failed: **move back**, then release | 10d: row `held`, object `quarantined`; then the transfer, when the item is outside the central area (§9.5) |
  | `Unlink` (`hard`, §9.5) | as `Quarantine`, then `destroy_started_at`, before the first deletion | `destroy_started_at` is committed | as `Quarantine`. A verified capture whose `destroy_started_at` could not be written ends in 10d as `held` + `quarantined` (nothing deleted) | the payload is deleted, then 10d: row `purged`, object `cleaned`. On an error or a signal mid-deletion, brot stops deleting and step 10d ends the claim as `quarantined`, with the row `held` and its `destroy_started_at` kept; the command exits with the error's code (or 130 / 143). `quarantine purge` finishes such a row at once, without waiting for the retention window; `object restore` refuses it (`BROT509`) |
  | `GitWorktreeRemove` (§6.2) | `effect_started_at`, before `git worktree remove` | git no longer lists the worktree | git still lists the worktree after the command returned: release with `BROT103` | 10d: `cleaned`. A directory still at the path is reported as left over (§6.2) |
  | `Trash` | `effect_started_at`, before `trash::delete` | `trash::delete` returns success | release | 10d: `cleaned` |
  | `GitBranchDeleteLocal` | none: the backup ref the transaction creates is the record | the `git update-ref --stdin` transaction commits | release | 10d: `cleaned` |
  | `GitPushDeleteLeased` | `effect_started_at`, before `git push` | `git push` exits 0 | release | `GitTrackingRefDelete`, then 10d: `cleaned` |
  | `GhPrClose` | none | `gh pr close` exits 0 | release | 10d: `cleaned` |
  | `MarkOnly` | none | — | — | 10d: `cleaned` |

  **Move back** (`Quarantine` and `hard` only). Any failure after a capture rename and before `verified_at` is committed (a mismatch, an I/O error during the re-walk, a signal) moves the item back to the original path with an exclusive rename, then releases with `BROT509` (or the failure's code). If the move back itself fails (the original path is occupied, its parent is gone, an I/O error), nothing is deleted: the row stays `pending`, the claim stays, and the run unlocks (10e) and refuses with `BROT509`, naming both paths. §8.3 names the commands that then end the claim.
- **10d. Finish.** In one transaction, which requires the group's `clean_claims` rows and, for `quarantine` and `hard`, the `pending` row still to exist: the final status; the row to `held` with `moved_at`, or to `purged` with `closed_at` (`hard`); every other member of the claim group to `cleaned` with the reason `cleaned with obj_<id>`; the `clean` action, whose `detail` records the mode, the effects, each backup ref with its SHA, and the cleared refusal keys; delete the group's claim rows. If a claim row or the `pending` row is missing, 10d refuses with `BROT508`, leaves the filesystem as it is, reports both paths, and leaves the object to `doctor --fix`'s missing-row rules (§8.3).
- **10e. Unlock.** Remove the emptied quarantine directories this attempt created or left (§9.5 "Empty directories"), then release the lock. This runs on every exit path: after 10d and the transfer, after a release, after a move back.

**Release** is the one way to end a claim without cleaning. A step-10b refusal, any effect failure before its point of no return (after a move back, when an item was captured), and SIGINT or SIGTERM before a point of no return all use it. In one transaction: set every member of the claim group back to its own prior status and re-derive it with the facts in hand (§3.5); mark a `pending` row `abandoned` (nothing remains moved); append a `clean` action with `detail` `{"outcome":"released","code":…}`; delete the group's claim rows. Then 10e. A second `object clean` after a release is not refused with `BROT508`.

**Signals.** brot checks for a pending SIGINT or SIGTERM before each effect and during the post-capture verification. Before any point of no return it moves a captured item back, releases, and exits 130 or 143 (`BROT901` / `BROT902`). After one, it finishes step 10d and then exits 130 or 143; a `hard` deletion stops mid-way and ends as the effect table says. A crash or SIGKILL leaves the claim in place; the operating system frees the lock, and `doctor --fix` recovers from the claim row and the phase markers (§8.3).

**A commit that fails.** If the transaction of step 10d or of a release cannot commit (a busy database, an I/O error), brot stops with the error's code and changes nothing more. What is left is the state a kill at that point would leave, and `doctor --fix` recovers it from the claim row and the markers (§8.3). A phase marker that cannot be committed is a different case: its step is not run, and the failure takes the path the text already gives for that step (the effect table of step 10c; "on failure" in the steps of §9.5).

**While an object is `cleaning`,** every write that could make it uncleanable or change its plan refuses with `BROT508` (§9.4). The lock, not the status, tells a live clean from a crashed one: `doctor --fix`, `object restore` and `quarantine purge` `try_lock` the same file first and only report when it is held.

### 9.2 Override gate (stage 7)

An override clears only the refusals it names (owner decision D-D). This departs from FR-DEL-9's wording, under which `--force` and `--force-agent` alone "both override type-check and sanity-pass refusals" (§9.7).

- A refusal is named with a repeatable `--override <key>` beside `--force` or `--force-agent`. A key is the refusal key printed with every overridable refusal, `<code>:<reason>`, for example `--override BROT504:dirty-tree`.
- `--force` only from a `human` caller with stdin on a TTY; otherwise `BROT402`, exit 4. `--force-agent` needs no TTY.
- `--force-agent` requires `--reason <text>`; without it, `BROT201`, exit 2. A human `--force` needs no reason and is never prompted for one; `--reason` is accepted with it and recorded when given.
- `--override` without `--force` or `--force-agent`, `--force` or `--force-agent` without any `--override`, and a key that is not overridable are each `BROT201`, exit 2. A key that matches no refusal of an object clears nothing there and is listed as unused.
- An override is recorded in the plan here and persisted in step 10a as one `override` action with the session, trust level, reason (empty when a human gave none), each cleared key, and the effect variant it selected. A released attempt keeps its `override` action (history is append-only). `object list` shows `! overridden` on an object for as long as its row holds any `override` action.
- No key clears the deny list (6c, 6d), the contained-object refusals (6e), or any refusal of stages 1, 2, 3 or 10.

| Key | Raised in | When | Overridable | Effect variant when cleared |
|---|---|---|---|---|
| `BROT504:dirty-tree` | 4 | worktree `git status` lists modified or untracked files; for a stale entry (§6.2), an index under the entry holds changes that are staged and not committed | yes | `git worktree remove --force` (one `--force`): git refuses a dirty tree without it. The plan lists the files that will be deleted. For a stale entry: the plain command, and the plan lists the staged paths |
| `BROT504:submodules` | 4 | worktree has an initialized submodule | yes | `git worktree remove --force` (one `--force`): git refuses any worktree with a submodule without it |
| `BROT504:submodule-unpushed-commits` | 4 | an initialized submodule of the worktree, or a submodule repository under a stale entry (§6.2), holds commits on no remote-tracking branch | yes | none of its own. For a live worktree it is raised only beside `submodules`, which selects the `--force`, so both keys must be named. For a stale entry it is raised alone, and the plain command runs. The plan lists the commits that will be deleted |
| `BROT504:unpushed-commits` | 4 | worktree HEAD has commits on no remote-tracking ref | yes | none: git removes the worktree without `--force`. A branch keeps its commits, and HEAD is under a backup ref |
| `BROT504:unmerged` | 4 | local branch neither merged into its base nor on a remote | yes | none: the same `update-ref` transaction, which writes the backup ref |
| `BROT504:no-check` | 4 | `custom` object with no check command | yes | none (`MarkOnly`) |
| `BROT506:escaping-symlink` | 6b | a symlink in a recursive delete points outside the root | yes | none: the link is removed or moved, never its target |
| `BROT504:locked` | 4 | worktree is locked | **no**: run `git worktree unlock` first; brot never passes `--force` twice | — |
| `BROT504:hidden-changes` | 4 | worktree has an `assume-unchanged` entry, or a `skip-worktree` entry whose path exists on disk | **no**: clear the bits first | — |
| `BROT504:unborn-head` | 4 | worktree HEAD has no commit | **no** | — |
| `BROT504:operation-in-progress` | 4 | worktree has a rebase, merge, cherry-pick, revert, bisect, sequencer or autostash in progress | **no**: finish or abort it first | — |
| `BROT504:checked-out` | 4 | local branch is checked out in a worktree, or named by a worktree's rebase or bisect | **no** | — |
| `BROT504:symbolic-ref` | 4 | the branch or tracking ref is a symbolic ref | **no** | — |
| `BROT504:partial-clone` | 4; step 10c for a remote branch's fetched tip | the repository does not hold, in its own object store, the complete history of the commits the backup refs will hold: the walk of that history fails or does not finish, or the repository is shallow, borrows objects through alternates, has a grafts file, or is configured as a partial clone (remote branch, local branch, worktree; §6.2) | **no** | — |
| `BROT504:remote-url` | 4 | the remote has other than one push URL, or an effective URL differs from the recorded one (§6.2) | **no** | — |

**Only two keys select `--force`:** `dirty-tree` and `submodules`. `--force` switches off git's own check of the working tree, so under either key brot repeats step 10b in full immediately before the command (§6.2); §9.6 lists what that leaves open. The other overridable refusals of a worktree select none. `unpushed-commits` and `escaping-symlink` need no `--force`: git's plain removal accepts those states, and its own refusal of a modified or untracked file stays in force. `submodule-unpushed-commits` selects none of its own, because for a live worktree it is raised only beside `submodules`. In the stale-entry plan (§6.2) no key selects `--force`: git removes a stale entry without it. `dirty-tree` (staged changes in an index under the entry) and `submodule-unpushed-commits` are raised there on the evidence of the entry alone, and clearing one by name runs the plain command.

### 9.3 `--dry-run` changes nothing

A dry run changes nothing in the registry's contents, the action log, any git repository, or the file tree (FR-DEL-5, C5). SQLite's own `-wal` and `-shm` sidecar files may be created when a read-only connection opens a WAL database that lacks them (sqlite.org/wal.html, "read-only databases"); they hold no registry content and are not counted as a change.
- The database opens read-only. A database behind the binary's schema is reported and the run stops with `BROT501`, exit 5, like a report-only `doctor` (§4); it never migrates or writes a backup.
- With no database file at all, nothing is registered: every ID is `BROT301`, exit 3, and no file or directory is created.
- An unknown calling session is shown as unknown and not inserted (§10.2's auto-create is skipped).
- Stage 2 reports its correction; stage 7 validates the override flags and persists nothing.
- Blockers whose evaluation would run a check command are not evaluated (step 2c), so no `check-run` action is written.
- Every read-only `git` call, in every run, uses `GIT_OPTIONAL_LOCKS=0`, so `git status` never refreshes the index, and every local call uses `GIT_NO_LAZY_FETCH=1`, so a partial clone never fetches objects.
- The only fetch is in step 10c, after the dry-run exit.
- The dry run exits at stage 8, before the confirm prompt, so it never prompts and never fails with `BROT205`.
- The printed plan equals the plan a real run would execute except for the quarantine `<n>`, which is the row ID assigned in step 10a; the dry run prints it as `<n>`. For an item outside the central area's volume the plan shows both places: the beside-item path of the capture and the central path of the transfer.

### 9.4 Commands by object status

Each cell is what the command does for an object in that stored status. "Hook" means a registration that arrives through `brot hook`: hooks fail open (FR-HOOK-8), so where the CLI refuses, the hook records nothing, writes the refusal to `hook.log` with `outcome=error`, and exits 0. A member of a claim group (step 10a) is `cleaning` like its leader.

| Command | `active` | `blocked` | `ready` | `keep` | `cleaning` | `quarantined` | `cleaned` | `gone` |
|---|---|---|---|---|---|---|---|---|
| `object clean` | pipeline | pipeline (stage 3 refuses while a blocker is open) | pipeline | `BROT503` | `BROT508` | `BROT503`: restore or purge it | `BROT503` | `BROT503`, except a worktree that git still lists: the stale-entry plan (§6.2) |
| `object restore` | `BROT301` (no `held` row) | `BROT301` | `BROT301` | `BROT301` | lock held: `BROT508`. Lock free with a `pending` row that has no `destroy_started_at` and whose item is in its attempt directory: moves the item back and releases (§9.5). Lock free with a `pending` row that has `destroy_started_at`: `BROT509`. Every other `cleaning` case with the lock free: `BROT508`. Both refusals name `doctor --fix` | restores the `held` row (§9.5). `BROT508` when its original path lies under the roots of an object in `cleaning`. `BROT509` when the row has an unfinished transfer, restore or deletion, or when its item is not in its attempt directory: run `doctor --fix` first. `BROT509` too when a restore across volumes would copy from or to a file system that is not on the copy stage's list (§9.5) | `BROT301` | `BROT301` |
| `quarantine purge` (by age) | no `held` row | no `held` row | no `held` row | no `held` row | skipped and reported (row `pending`, never purged) | purges a `held` row past retention, and a row whose deletion has started at once; skipped and reported while its lock is held or its evidence is unavailable | no `held` row | no `held` row |
| `quarantine purge <id>…` | `BROT301` (no `held` row) | `BROT301` | `BROT301` | `BROT301` | `BROT508` | purges the `held` row now, whatever its age (consent as for purge) | `BROT301` | `BROT301` |
| `object mark-cleaned` | as built (§11; `BROT503` while still present) | as built | as built | `BROT503` | `BROT508` | `BROT503`: purge it instead | as built | as built |
| `object update --status keep`, `object validate --keep` | pins | pins | pins | `BROT503` | `BROT508` | `BROT503` | `BROT503` | `BROT503` |
| `object update --status active` (unpin; `agent`/`human` only) | `BROT503` | `BROT503` | `BROT503` | unpins | `BROT508` | `BROT503` | `BROT503` | `BROT503` |
| `object validate` | allowed | allowed | allowed | allowed | `BROT508` | allowed | allowed | allowed |
| `blocker add`; `object register --blocked-by-*` | allowed | allowed | allowed | allowed | `BROT508` (hook: not recorded) | allowed | allowed | allowed |
| `object register` (same locator, no blockers) | merges | merges | merges | merges | `BROT508` (hook: not recorded) | records the registration; status stays `quarantined` until purge or restore | revives to `active` (but see the next row) | revives to `active` (but see the next row) |
| `object register` inside another `cleaning` object's roots: a new path, or a revival of a `cleaned`/`gone` object | — | — | — | — | — | — | `BROT508` (hook: not recorded) | `BROT508` (hook: not recorded) |
| `blocker resolve`, `object note`, `object link` | allowed | allowed | allowed | allowed | allowed | allowed | allowed | allowed |
| Existence reconciliation (`clean` stage 2, `doctor --fix`) | `gone` when missing; `unknown` (no change) when its containing directory is missing | same as `active` | same as `active` | stays `keep`; reported | never; claim recovery only (§8.3) | stays; reported | stays | stays; a `gone` worktree found present is corrected by `clean` step 2b |
| `doctor --fix` recovery | — | — | — | — | from the claim row and its markers, only when the lock is free (§8.3) | `held`-row rules (§8.3), only when the lock is free | — | — |
| `doctor --fix --assume-lost <id>` (`agent`/`human` only) | `BROT503` | `BROT503` | `BROT503` | `BROT503` | ends a claim that recovery reports and cannot end (§8.3); otherwise `BROT503` | ends a `held` row that recovery reports and cannot end (§8.3); otherwise `BROT503` | `BROT503` | `BROT503` |

"As built" means the P02 behavior of `object mark-cleaned` described in §11 and §14 `BROT503`. P05 adds the `quarantined` refusal; today that command would overwrite `quarantined`.

**Registration checks the type (from P05).** `object register` refuses with `BROT201` a path whose type on disk contradicts `--type`: a directory as `file`, a regular file as `directory`, a linked worktree (step 6d) as `directory`. A path that does not exist yet is accepted; a hook registration follows the same rule and records nothing. So two objects of different types can no longer be registered for one existing path, and exception 2 of step 6e serves only rows written before P05.

### 9.5 Modes and the quarantine area (FR-DEL-10–14)

The mode applies to `file` and `directory` objects only (D-4). It is resolved in this order: the `--mode` flag, then the per-type config key, then the global config key, then the default `quarantine` (FR-DEL-10). A project config may not choose `hard` (§13). For every other type the flag is accepted, because a batch may mix types, and has no effect; the plan prints `mode: not applicable`.

**Exclusive rename.** Every rename below is relative to an opened parent directory, never follows a symlink, and never replaces an existing entry: `renameat2(RENAME_NOREPLACE)` on Linux, `renameatx_np(RENAME_EXCL)` on macOS, through a safe wrapper crate (`rustix`), because the workspace forbids `unsafe` (R06). `EEXIST` means the destination is occupied; a dangling symlink and an empty directory count as occupied. A filesystem that does not support the exclusive form refuses with `BROT509`; there is no fallback to a plain rename (V10), which silently replaces an empty directory.

**Quarantine areas.** There are two kinds.
- The **central area** is `<db-dir>/quarantine/`, beside the database file, so `BROT_DB` moves it with the database, like the locks.
- A **beside-item area** is `<parent>/.brot-quarantine-<uid>/`, where `<parent>` is the item's parent directory. It is on the item's own volume, and it is named per user, so two users cleaning in one shared directory (`/tmp`) never share an area.

Both have the same layout:

```
<area>/<machine_id>/area.json                       the area marker: a random area ID
<area>/<machine_id>/<obj-id>/<n>/                   the attempt directory of quarantine row <n>
<area>/<machine_id>/<obj-id>/<n>/record.json        the record (below)
<area>/<machine_id>/<obj-id>/<n>/item/<basename>    the quarantined item, under its own name: the item path
<area>/<machine_id>/<obj-id>/<n>/manifest.json      only for an item that was copied (the transfer manifest)
<area>/<machine_id>/<obj-id>/<n>.incoming/          central area only: a transfer's copy until it is verified
<area>/<machine_id>/<obj-id>/<n>.restoring/         beside-item area only: a cross-volume restore's copy until it is published
```

- **Which area.** A capture uses the central area when the item's parent directory has the same `st_dev` as `<db-dir>/quarantine/`, and otherwise the beside-item area. A rename into the central area that fails with `EXDEV` (two mounts of one filesystem with equal `st_dev`) moves nothing; brot removes the unused attempt directory and repeats the capture in the beside-item area.
- **Creation.** brot creates `<area>`, `<machine_id>/` and `<obj-id>/` with `mkdirat` when absent, and each attempt directory **exclusively** (`mkdirat`, failing with `EEXIST` when present: `BROT509`, release). Every component is opened without following symlinks and must be a real directory owned by the current user; otherwise `BROT509`, release. A new or empty `<machine_id>/` gets its `area.json`, created exclusively and flushed; a `<machine_id>/` that has entries and no readable `area.json` is not brot's: `BROT509`.
- **The area-marker lock.** One advisory lock for the whole registry, `<db-dir>/locks/areas.lock`, keeps a sweep from removing an `area.json` that another brot process is about to rely on. A process holds it **shared** from the moment it opens or creates a `<machine_id>/` until its row records that area's ID: capture steps 2 and 3, and step T2 for the central area. For the staging directory of a cross-volume restore (step R3), whose area no row records, it holds the lock until `<n>.restoring/` exists there. The sweep of "Empty directories" takes it **exclusive**, with `try_lock`, for the whole of: listing `<machine_id>/` to see that it holds only `area.json`, checking that no `pending` or `held` row records the area ID, unlinking `area.json`, and removing `<machine_id>/`. The listing is under the hold, so a restore's staging directory `<n>.restoring/`, which no row records, is either there to be seen or cannot be created until the sweep is done. A sweep that cannot take it leaves that marker and that directory to a later sweep. Until that later sweep, a beside-item area that holds only its marker stays in the parent directory, and a clean of that parent refuses with `BROT505` (step 6d denies every `.brot-quarantine-<digits>` directory). The sweep of an `<obj-id>/` directory, and of the attempt directories in it, runs under that object's lock (step 10a). The order is always the object's lock first, then this one. A `brot hook` process never takes either lock: a hook never touches a quarantine area.
- **Inside an attempt directory** are `record.json`, the directory `item/` with exactly one entry, and for a copied item `manifest.json`. The item keeps its own name inside `item/`, so no item name can collide with the record.

**The record (owner decision D-E).** `record.json` lets a person who opens a quarantine folder see what each item is and where it came from, without the database:

```json
{
  "format": 1,
  "object_id": "obj_9",
  "object_type": "directory",
  "original_path": "/Users/s/tmp/job",
  "captured_at": "2026-11-14T09:14:03.120Z",
  "brot_version": "0.5.0",
  "machine_id": "…",
  "area_id": "…",
  "attempt_token": "…",
  "restore_command": "brot object restore obj_9"
}
```

- It is created exclusively and flushed, with its directory, **before** the capture rename, so an item never sits in a quarantine area without it. A copy of the item (a transfer, a cross-volume restore) gets its own record, with the area ID of the place it is in, before any content is copied.
- `original_path` is a JSON string. A registered path is always valid UTF-8: `canonicalize` refuses any other path with `BROT201` (as built). The format still defines the other case, so that it never needs a second version: a path that is not valid UTF-8 would be written with each invalid sequence replaced by U+FFFD, plus a field `original_path_hex` holding the exact bytes in lowercase hexadecimal, which is then the authoritative one.
- **The database stays authoritative.** The record is for a person. brot reads exactly two things from the quarantine folders, for the identity check below: `area_id` from `area.json` and `attempt_token` from `record.json`. It never takes a path, a status or a command from them.
- `hard` mode and purge delete the payload first, then `manifest.json`, then `record.json`, then `rmdir` the directories.

**Identity check.** Recovery, `object restore`, `quarantine purge` and the copy stage act on a row's quarantine directory only when it proves it is the one the row means:
- the row's **evidence is available** when the `area.json` of the row's area holds the row's `area_id`. A volume that is not mounted, another disk mounted at the same path, and a deleted area all fail this test;
- an attempt directory is **the row's** when its `record.json` holds the row's `attempt_token`.

When either test fails, the evidence is unavailable: the command refuses with `BROT509`, or skips and reports, and changes nothing. In an available area, an attempt directory that does not exist is absent, and so is one that holds neither an item nor a record: removing the record and then the directory are the last two steps of every deletion. A rule may use that fact together with a phase marker (§8.3), never alone. A row whose evidence never comes back is ended by `doctor --fix --assume-lost` (§8.3).

**Capture, then verify** (step 10c; `quarantine` and `hard`).
1. Check that the parent directory still has its step-6a identity.
2. Choose the area, create the attempt directory with its empty `item/`, and write and flush `record.json`.
3. In one short transaction write `capture_started_at`, the area's `area_id`, and the item path.
4. Exclusive-rename the root into the item path.
5. `fstatat` the item and re-walk it. Its identity `(st_dev, st_ino, file type)` and walk manifest must equal step 6a's, **except the root entry's ctime**, which the rename itself changes (descendants keep theirs; step 10b still compares the root's ctime).
6. On a match, flush the two directories the rename changed (the original's parent and `item/`; the call is the one "Flush" names below), then commit `verified_at` in its own short transaction.

Only a row with `verified_at` ever becomes `held`. Any failure before that takes the **move back** path of step 10c. Retention defaults to 14 days (FR-DEL-14). Nothing expires on its own.

- **`trash`:** the `trash` crate (5.3.0; the README says "The library supports Windows, macOS, …"), compiled only for `target_os = "macos"`. Choosing it on Linux is `BROT203`, exit 2 (FR-DEL-12). `trash` skips the capture: the item stays recoverable from the Trash. Step 10b still runs. For a `file` object that is a symlink, the link itself must go to the Trash and its target must stay; that the `trash` crate does this is not verified, and P05-TS19 tests it.
- **`hard`:** capture and verify exactly as `quarantine` does, in whichever area the capture chose; then commit `destroy_started_at`; then delete the payload at its item path by the deletion rule below; then the record and the directories. `rmdir` leaves anything unexpected in place and reports it. Step 10d marks the row `purged` and the object `cleaned` (FR-DEL-13). Deleting from the brot-owned location, instead of the original path, means a path swapped after verification is never what gets removed. A `hard` item is never transferred.

**Deleting inside an attempt directory.** One rule serves every deletion brot performs inside a brot-owned attempt directory: `hard`, purge, the abandon of an unfinished copy, steps T10 and R7 below, and the deletions that recovery finishes (§8.3).
- The deletion is recursive from an opened directory, never follows a symlink and never crosses a mount (step 6c's test, repeated per entry).
- **A directory without owner write or search permission.** A capture or a faithful copy keeps such a mode, and it stops an ordinary recursive delete partway. Before brot removes a directory's entries, when the directory's mode lacks owner write or search permission, brot adds them with `fchmod` on the opened directory. The directory is about to be deleted, and it lies inside brot's own area.
- **A user-immutable or user-append-only flag** (`UF_IMMUTABLE`, `UF_APPEND`; shown as `uchg` and `uappnd` on macOS; Linux has no flag that an unprivileged user can set or clear). Before brot unlinks an entry that carries one, it clears that flag, but only when every link to the entry is inside the item: its link count equals the number of its names in the item, which brot counts by walking the item before it deletes anything. So no file outside the item loses a flag. On a directory the flag also forbids removing its entries and changing its mode, so it is cleared first, before the mode is widened and before the entries are removed.
- **Anything else that blocks the deletion is not changed:** a system-immutable flag, a Linux immutable attribute, an entry owned by another user, a directory the owner cannot read (it cannot be opened), a flagged file with a link outside the item. The deletion stops there, and each operation says what becomes of the remainder: `hard` and purge leave the row `held`, and every later purge retries it; T10 and R7 record it in `source_left_path`; a copy that an abandon could not remove is left and reported.

#### The transfer: copy, verify, delete (owner decision D-C)

An item whose volume is not the central area's is first captured into the beside-item area, by the rename above. After step 10d it is `held` there, complete and restorable, and **the clean has succeeded** whatever happens next. The transfer then moves it to the central area. It is a separate stage with three rules:
- **Copy, verify, then delete.** Nothing is deleted on the strength of a copy that was not flushed and verified.
- **Refuse rather than copy with a loss, for everything the manifest covers.** Where the copy cannot carry a field of the transfer manifest exactly, the transfer is refused and the item stays `held` where the capture put it. What the manifest does not cover is neither checked nor carried. §9.6 lists it; the three that matter are a macOS access-control list (V15), the layout of a sparse file, and the extended attributes that the operating system manages itself ("Attributes the operating system manages", below).
- **A failure never loses the item.** Until the marker of step T9, the beside-item copy is the item and the central copy is disposable. From that marker on, the central copy is the item.

It runs once, in the same `object clean` command, after step 10d and before step 10e, under the object's lock. No later command retries it: an item it leaves in the beside-item area is an ordinary `held` item that `object restore` and `quarantine purge` handle there. Its outcome never changes the command's exit status. It is printed on stderr, is part of the object's result in every output format, and is recorded as a second `clean` action whose `detail.outcome` is `transferred`, `transferred-source-left`, `transfer-refused` or `transfer-abandoned`, with the reason. `transfer-refused` means the transfer stopped in T1 or T2, before anything was written in the central area. `transfer-abandoned` means it stopped in T3 to T9, and what it had written there was removed.

**Steps.** "The source" is the beside-item attempt directory; "the destination" is `<n>.incoming/` in the central area.

| # | Step | On failure |
|---|---|---|
| T1 | First test the file-system types of both volumes ("Where the copy stage runs", below). Then **walk the source item and build the transfer manifest** in memory (below). Each regular file is read once here for its SHA-256. Before brot reads an entry it takes the entry's first stability snapshot ("The stability snapshot", below) | a refusal of the table below, or any error: no file was written; the transfer is refused |
| T2 | Make sure the central area exists (its `<machine_id>/` and `area.json`). **Record the start** in one transaction: `transfer_started_at`, `transfer_area_id` (the central area's ID) and `manifest_sha256` | the transfer is refused |
| T3 | Create `<n>.incoming/` exclusively, with `item/`. It must be on the mount whose type T1 tested ("Where the copy stage runs"). Write `manifest.json` and the destination's `record.json`, each created exclusively. **Flush both files and the directory before any content is copied** | abandon |
| T4 | **Copy** every entry, parents first, each created exclusively (below). brot hashes what it reads from the source; a hash that differs from the manifest means the source changed. It takes each entry's stability snapshot again before and after reading it; a snapshot that differs from the entry's first one means the same | abandon |
| T5 | **Flush** every destination file and directory (below) | abandon |
| T6 | **Verify:** re-read the destination and compare it with the manifest (below). This does not trust the copy | abandon |
| T7 | **Second walk of the source:** every entry, and the set of names, must equal the entry's validated stability snapshot (T1, T4) | abandon: the source changed, so it stays the item |
| T8 | Exclusive-rename `<n>.incoming/` to `<n>/` and flush `<obj-id>/` | abandon |
| T9 | **Commit the point of no return:** one transaction writes `source_delete_started_at` | abandon |
| T10 | **Delete the source**, deepest entries first, by the deletion rule above. Immediately before each `unlinkat`, `fstatat` the entry and compare it with its validated stability snapshot, in the fields that "Source stability" lists for that kind of entry. For each entry the order is: compare, then relax what the deletion rule allows, then unlink. On the first difference or error, stop | the rest of the source is left (below) |
| T11 | **Close** in one transaction: the row's item path and `area_id` now name the central copy; method `copy-verify-delete`; `transfer_started_at`, `transfer_area_id` and `source_delete_started_at` are cleared; `source_left_path` is set when part of the source remains; the `clean` action | the row is closed by `doctor --fix` (§8.3) |

**Abandon** (T3–T9, and SIGINT or SIGTERM before T9): remove the destination (`<n>.incoming/`, or `<n>/` after T8); clear `transfer_started_at`, `transfer_area_id` and `manifest_sha256`; write the `clean` action. The item is `held` in the beside-item area as before. A signal after T9 lets T10 and T11 finish, then the command exits 130 or 143.

**The transfer manifest.** `manifest.json` lists every entry of the item, the item's root included, sorted by path bytes. `manifest_sha256` is the SHA-256 of the file's bytes.

| Field | For | Content |
|---|---|---|
| `path_hex` | every entry | the path relative to the item, as raw bytes in lowercase hexadecimal (a name inside a directory need not be UTF-8) |
| `type` | every entry | `file`, `dir` or `symlink` |
| `size` | files | length in bytes |
| `mode`, `uid`, `gid` | every entry | permission bits and owner |
| `mtime_ns` | every entry | modification time in nanoseconds |
| `link_target_hex` | symlinks | the link's text, as raw bytes in hexadecimal; never resolved |
| `hardlink_group` | files with more than one link | a number shared by the entries that are one inode |
| `xattrs` | every entry | each extended-attribute name with the SHA-256 of its value (on macOS this includes the resource fork), except the names the operating system manages itself (below) |
| `flags` | every entry | file flags (`st_flags` on macOS; the inode flags of `FS_IOC_GETFLAGS` on Linux) |
| `sha256` | files | SHA-256 of the content |

**Attributes the operating system manages.** A short list of extended attributes, each given by name, is left out of the manifest, because the operating system sets them itself and ignores what a program writes. The list holds one name today: `com.apple.provenance` (macOS). Observed on macOS 27.2: files created in one session carried one value, a file created by another application carried another, and writing a different value returned success and changed nothing. With that name in the manifest, an item created under another application than the one that runs brot could never pass T6, and its transfer would always stop. A name on the list is not read into the manifest, not written to the copy and not compared in T6. Every listed name found on the item is recorded in the `clean` action. The list is closed and by name: there is no general rule that an attribute brot could not set is left out, because that would hide real losses. The list grows only through the P05-T01 spike (V14), one name at a time, each with the observation that the operating system overrides it.

**Refusals.** Each one stops the transfer and leaves the item `held` in the beside-item area. The first four rows are found by the walk of T1, so the outcome is `transfer-refused`. The last three are found during the copy or its verification (T4 to T6), so the transfer is abandoned and the outcome is `transfer-abandoned`. Two more stops are described in their own paragraphs below: a file-system type that is not on the stage's list ("Where the copy stage runs"; tested first in T1, so `transfer-refused`), and a clock that moves backward ("A clock that moves backward").

| Found | Why it refuses |
|---|---|
| A FIFO, socket or device anywhere in the item | A copy cannot carry it, and opening a FIFO blocks the reader. The type comes from `fstatat`; brot never opens such an entry. A regular file is opened with `O_NOFOLLOW` and `O_NONBLOCK`, and the open descriptor must show the same regular file, so a FIFO swapped in after the `fstatat` cannot block either |
| A file whose link count is larger than the number of its names inside the item | It is hard-linked to a file outside the item; a copy would split the link |
| An entry that cannot be read (the file, its attributes or its flags) | It could not be verified |
| A mount point inside the item (step 6c) | The copy never crosses a mount |
| A destination entry that already exists (`EEXIST`) | Two source names collide on the destination: its volume ignores case or normalizes Unicode. Every destination entry is created exclusively (`mkdirat`, `openat` with `O_CREAT` and `O_EXCL`, `symlinkat`, `linkat`), so a collision is an error and never a silent merge |
| Metadata the destination does not hold | Setting a mode, owner, time, attribute or flag fails, or step T6 reads back another value (for example a volume with coarser timestamps) |
| No space, or any I/O error | The copy is incomplete |

**Copy (T4).** brot copies with its own loop over open descriptors; it uses no copy tool and not `std::fs::copy`, because no tool tried preserved everything (see "Tried and not tried"). The copy has three steps, and their order matters.
1. **Create every entry, parents first.** A directory is made with `mkdirat` and mode `0700`, so brot can create its children whatever its recorded mode is. A file is made with mode `0600`; its content is read from the source descriptor and written to the new descriptor. A symlink is made with `symlinkat` from the recorded text. The second and later members of a hard-link group are made with `linkat` to the first.
2. **Set the recorded mode, owner, attributes and times, deepest entries first.** By then every child of a directory and every name of a hard-link group exists. A hard-link group is one inode, so its metadata is set once, through one of its names. Set before the children exist, a mode without write permission would stop brot from creating a child in the directory (observed).
3. **Set the recorded flags, deepest entries first,** once every entry has its other metadata; a hard-link group's flags are set once. An immutable flag forbids a new link to the file, and any change of its mode, times or attributes through any of its names (observed), so it has to come last of all.

**The stability snapshot.** For each source entry brot records the stability fields `(st_dev, st_ino, type, size, mtime, ctime, link count)` from the open descriptor three times: in T1, before it reads the entry for the manifest; in T4, before it reads the entry's content; and in T4 again, after that read. Unless all three are equal in every field, the transfer stops and the source stays the item (found in T1: refused; found in T4: abandoned). A record taken only after the read would not do: a program that already had the file open could write new content after brot's last read and before the record, and the record would then describe bytes that were never copied. T7 and T10 compare against this validated snapshot.

**Fresh entries.** Equal snapshots prove that nothing was written only where every write moves a timestamp. A write that lands in the same timestamp tick as the entry's last change does not move it. Ticks can be coarse: FAT keeps mtime to 2 seconds, and some kernels stamp files from a clock that advances only every few milliseconds. So before brot takes the first snapshot of an entry, the entry's mtime and ctime must both be at least 3 seconds older than the current time. 3 seconds exceeds a tick of 2 seconds, the coarsest the rule is built for; every file system the stage runs on has a finer one ("Where the copy stage runs", below). brot waits for an entry that is too fresh. The waits of one transfer add up to at most 15 seconds; an entry that is still too fresh then stops the transfer.
- *Why a later write is then visible.* A write is stamped at most one tick before the moment it happens. The recorded stamp was more than one tick old when the first snapshot was taken. So the new stamp is later than the recorded one, and the next comparison differs.
- *What it costs.* The capture rename has just changed the ctime of the item's root, so every transfer waits about 3 seconds once.
- *What it assumes, and what enforces it.* "The current time" is the system's real-time clock. The rule assumes that the file system stamps files with that clock, and that the clock does not move backward while the stage runs. Neither is taken on trust: "Where the copy stage runs" allows only a file system the local kernel is known to stamp, and "A clock that moves backward" stops the stage when the clock does (both below). An entry whose mtime or ctime lies in the future (a file from a machine with another clock) never becomes old enough: its transfer stops, and the item stays `held` beside its original.
- *Not tried.* APFS has nanosecond timestamps, so this rule could not be exercised there, and Linux is untested (V16). The tests use a `FakeFs` with 2-second ticks.

**Where the copy stage runs.** The rule for fresh entries is sound only when the file system stamps its files with the clock brot reads. brot does not take that on trust. A transfer, and a restore across volumes, runs only when the volume of the source and the volume of the destination each have a file-system type on a closed list of types for which this has been observed. Today the list holds one name:

| Platform | Type, as the mount table names it | Timestamp tick | Why it is on the list |
|---|---|---|---|
| macOS | `apfs` | 1 nanosecond | every observation behind this section was made on it; the kernel that runs brot stamps its files |

Every other type is refused: a network file system, a FUSE file system, FAT, any local file system that is not on the list yet, and a type that cannot be read. These are candidates, and none of them is on the list:

| Platform | Candidate | What the P05-T01 spike must verify on a real volume before the name is added |
|---|---|---|
| macOS | `hfs` | its timestamp tick (documented as 1 second), and that a write is stamped from the local real-time clock |
| Linux | `ext4`, `xfs`, `btrfs`, `tmpfs` | for each: the tick a write's mtime and ctime actually move by, that it is no coarser than 2 seconds, and that the stamp comes from the local real-time clock |

- **How the type is read.** From the mount that holds the opened directory itself, never by matching a path prefix: on Linux the `/proc/self/mountinfo` line whose mount ID is the directory's (`statx` `STATX_MNT_ID`); on macOS `fstatfs` on the opened directory (`f_fstypename`). Step 6c keeps every entry of the item on that same mount.
- **Which directories are tested.** On the source side, the attempt directory that holds the item. On the destination side, the directory the copy is made in does not exist yet, so brot tests the nearest one that does and then holds the new directory to it. For a transfer, T1 tests the central area's root `<db-dir>/quarantine/`, which the capture has already found or created; `<n>.incoming/`, once T3 has created it, must be on the mount that T1 tested (the same `st_dev`, and on Linux the same mount ID), or the transfer is abandoned before any content is copied. For a restore, R2 tests the parent directory of the original path; `<n>.restoring/`, once R3 has created it, must be on the mount that R2 tested, or the restore is abandoned. So a mount of another type at `<machine_id>/`, at `<obj-id>/` or at the beside-item area never receives a copy.
- **A transfer.** The test is the first thing T1 does, before any entry is read. A refusal leaves the item `held` where the capture put it, with outcome `transfer-refused` and a reason that names the type and says whether it is the source's or the destination's.
- **A restore across volumes.** The test is the first thing R2 does. A refusal abandons the restore, which clears `restore_started_at`; the command returns `BROT509` and names the type; nothing is copied, and the item stays `held` in the central area. A missing parent directory of the original path is not this refusal: it is `BROT507`, as before. A same-volume restore is one rename and needs no such test.
- **How the list grows.** Only by name, and only through the P05-T01 spike, which runs before any copy code and on Linux as well as macOS. Until it adds Linux names, no transfer runs on Linux, and an item under a tmpfs `/tmp` stays quarantined beside its original (§9.6).

**A clock that moves backward.** The rule for fresh entries also needs the real-time clock not to move backward between an entry's first snapshot and its last comparison. brot checks that too. It reads the real-time clock and the monotonic clock together, takes the difference (real-time minus monotonic), and keeps the largest difference it has read in this stage. A forward jump raises that largest value, so it cannot hide a later step back. The clock has moved backward when a reading is more than 0.5 seconds below the largest one.
- **When it reads.** When the stage starts; every time it reads the current time for the rule for fresh entries, so that a clock set forward at that moment is recorded in the largest value; immediately after every comparison of a stability snapshot (the two of T4, each one of T7, each one of T10), which in T10 is before the `unlinkat` that follows; and immediately before the commit of T9. A comparison counts only when the reading that follows it passes. A restore across volumes reads at the matching points: when it starts, with every reading for the rule for fresh entries, after every comparison of R3, R4 and R7, and immediately before the commit of R5.
- **What it does.** A transfer: before the commit of T9 the transfer stops, as a refusal in T1 and T2 (`transfer-refused`) and as an abandon from T3 on (`transfer-abandoned`); after that commit brot stops deleting, and the rest of the source is left ("A source that cannot be fully deleted"). A restore across volumes: before the commit of R5, abandon; after it, stop deleting in R7, and what is left is recorded as R7 says.
- **Why 0.5 seconds.** The margin is 3 seconds and a tick is at most 2 seconds, which leaves 1 second. After a move back of at most 0.5 seconds, a later write is still stamped later than the recorded stamp.
- **What it cannot see.** A step back that is undone again between two readings. A write in that interval escapes only if its stamp equals the recorded one, which needs a step as large as the entry's age (§9.6).

**Flush (T3, T5, T8).** Every destination file is flushed through its descriptor, and every destination directory through a descriptor opened on it, deepest first, ending with `<n>.incoming/` and `<obj-id>/`. The call is `File::sync_all`. On macOS it issues `fcntl(F_FULLFSYNC)`, the only call there that asks the drive to persist; plain `fsync` on macOS does not. On Linux it issues `fsync`. What this does not guarantee: a drive or a virtual disk that reports a flush it did not perform; a network or FUSE filesystem that ignores the request; and step T6 may be served from the operating system's cache, so it proves what the kernel holds after the flush, not what a platter holds.

**The marker is as durable as the copy.** The transactions that write `source_delete_started_at` (T9) and `restore_publish_started_at` (below) run with `PRAGMA fullfsync = ON`, so on macOS SQLite syncs its log with `F_FULLFSYNC` too; elsewhere `synchronous = FULL` (§3.1) already uses `fsync`. Without this, a power loss could keep the deletions of T10 and lose the marker that explains them. Hook connections never set the pragma.

**Verify (T6).** brot walks the destination and requires the same set of entries as the manifest, no more and no fewer, and for each entry the same value in every manifest field, with `sha256` computed from the destination's content. The names on the operating-system list above are not compared, on either side. One difference is accepted: an extended attribute on the destination that is not in the manifest and that brot did not write (the operating system added it). Such a name is listed in the `clean` action.

**Source stability (T7, T10).** The source must not change between the copy and its removal.

**T7** compares every entry, and the set of names, with the validated stability snapshot. It catches any entry that was written, replaced, added or removed since its first snapshot: a write changes mtime and ctime, a replacement changes the inode, an attribute or link change changes ctime. brot's own work does not disturb this comparison: nothing is deleted between T1 and T7, and reading a file or listing a directory changes neither its mtime nor its ctime (observed).

**T10** repeats the comparison immediately before each `unlinkat`. By then brot's own deletions have changed some recorded values, so the fields compared depend on the entry:

| Entry | Compared with its stability snapshot | Why not every field |
|---|---|---|
| A file with one link; a symlink; the first name of a hard-link group that T10 reaches | every field: device, inode, type, size, mtime, ctime, link count | — |
| A later name of a hard-link group | device, inode, type, size, mtime. The link count must be the recorded one less the names T10 has already unlinked | unlinking one name changes the ctime and the link count of the other names, and leaves their size and mtime (observed). Clearing a flag changes ctime too |
| A directory, when brot opens it to delete its entries | every field, read from the open descriptor | nothing inside it has been deleted yet, and deletions elsewhere do not change it (observed) |
| A directory, when brot removes it | device, inode, type | deleting its entries changed its size, mtime, ctime and link count (observed), and brot may have widened its mode. `unlinkat(AT_REMOVEDIR)` fails on a directory that is not empty, and that is the test that nothing was added to it |

So a nested tree with hard links is deleted completely when nothing else touched it, and a file created in the source after T7 is never deleted: its directory cannot be removed, and it is left and reported. §9.6 states the window that remains.

**A source that cannot be fully deleted.** Something the deletion rule does not relax, an I/O error, or a difference found in T10 stops the deletion partway. The verified central copy is the item. What is left of the source is not touched again: its attempt directory is recorded in `source_left_path`, reported by this command, by `quarantine list` and by every `doctor` run while it exists, and never removed automatically. A person removes it. A directory in that remainder may have the owner write and search permission brot added, and a file may have lost a user flag; the central copy has the recorded values. The column holds one path, the latest. If a later restore across volumes of the same row leaves a remainder too (R7), it replaces the transfer's path there; the transfer's remainder is then still reported, as a brot-owned directory that is not empty and that no live row needs (§8.3 "Empty directories").

**Requirements this stage answers.** The copy stage was removed in revision 1 because four round-1 findings showed the old text was unsafe. Each "Change/test" requirement of those findings, and the sentence that meets it:

| Finding | Requirement | Met by |
|---|---|---|
| Codex round 1 #3 | "a source-stability guarantee spanning verification and removal" | "The stability snapshot" (T1, T4), "Fresh entries", T7 and T10, "Source stability" |
| | "If that guarantee cannot be established, preserve the source and refuse" | T7's failure column; "Abandon" |
| | "Apply the same rule when restore removes its quarantine source" | Cross-volume restore, steps R4 and R7 |
| | test: writes and new entries during copying and immediately after verification | P05-TS28 |
| Codex round 1 #4 | "a complete manifest" | "The transfer manifest" |
| | "preservation requirements" | "Refusals" and "Verify (T6)" |
| | "durable destination publication" | T5, T8, "Flush" |
| | "ordering before source removal"; "Persist sufficient evidence before destructive work" | T3 (manifest flushed first), T2 (its digest in the row), T9 before T10, "The marker is as durable as the copy" |
| | "SQLite `synchronous=FULL` does not provide these filesystem guarantees" | "Flush"; "The marker is as durable as the copy" |
| | test: durability failures, corrupted or replaced destinations, missing entries, symlinks, resource forks | P05-TS28, P05-TS29 |
| Second reviewer round 1 B5 | a marker and a manifest hash "written in their own transaction after verify and before the first unlink" | T9 (`source_delete_started_at`), T2 (`manifest_sha256`) |
| | "Recovery then needs no human: no marker means discard the destination …; marker present means the destination is complete" | §8.3, rows "transfer started" and "source deletion started" |
| | "Specify the manifest to cover entry set, symlink text, and directories, and refuse special files" | "The transfer manifest"; "Refusals" row 1 |
| | Ctrl-C, a full disk and a verify mismatch have a defined path; leftovers are removed | "Abandon"; "Empty directories" |
| | test: "Split P05-TS10 into mid-copy and mid-delete, asserting which side survives" | P05-TS29 |
| Second reviewer round 1 B7 | a no-replace rename; occupancy tested by the rename itself | "Exclusive rename"; restore steps R6 and the same-volume restore |
| | "Mark the row before deleting files in purge" | `destroy_started_at` (purge, `hard`) |
| | `doctor` rules for `held` rows; a crash after the rename into place | §8.3 "Rows in `held`"; `restore_started_at`, `restore_publish_started_at` |
| | "Refuse a row whose `quarantine_path` does not resolve inside the quarantine root" | "Identity check" |

**Tried and not tried.** Observed on 2026-11-14 on macOS 27.2 (APFS) with Apple git 2.54.0, in scratch directories:
- No stock copy tool preserved everything. `cp -a` split hard links. `rsync -a` and `rsync -aHE` lost extended attributes and resource forks. `ditto` blocked on a FIFO. Rust's `std::fs::copy` follows symlinks and blocks on a FIFO.
- On a case-insensitive destination every tool merged `README` and `readme` into one file and exited 0.
- A killed `cp` left a truncated file under its final name, and a partial tree looked like a valid smaller tree. Hence the `.incoming` name and the rule that only a recorded phase says a copy is complete.
- A `uchg` flag or a mode-0500 directory made `rm -rf` fail partway with some files already deleted.
- Plain `rename(2)` replaced an empty directory silently; only the exclusive form refused every collision.
- Deleting a child changed its parent directory's size, mtime, ctime and link count, and left a sibling directory unchanged. Unlinking one name of a hard-linked file changed the other name's ctime and link count and left its size and mtime. Reading a file and listing a directory changed neither mtime nor ctime. A write through a descriptor that was already open, made after a read, changed the file's mtime and ctime, so a snapshot taken before the read differed from one taken after it.
- A mode-0500 directory, a `uchg` or `uappnd` file and a `uchg` directory each stopped a delete. After `fchmod` on the opened directory added owner write and search permission, and after the flag was cleared, the delete completed. A second link to a `uchg` file, and a child in a mode-0500 directory, could not be created. With `uchg` set, `fchmod` on the directory failed, and so did a change of mode, times or attributes through another name of a hard-linked file. Setting the system flag `schg` without root failed.
- The last step of a cross-volume restore, from a staging folder beside the original path to that path, is a same-volume rename.
- `fcntl(F_FULLFSYNC)` on a directory descriptor returned success, for both directories of a rename.
- Every new file carried the extended attribute `com.apple.provenance`; a file created by another application carried another value; writing a different value returned success and changed nothing.

Not tried: a volume of any type but APFS; a clock that moves backward; **anything on Linux**, where `/tmp` is often a separate tmpfs volume, so the transfer will be the common case there once its file systems are on the list (`renameat2`, tmpfs, `fsync` behaviour, inode flags); that Rust's `File::sync_all` issues `F_FULLFSYNC` for a directory, which the copy stage and capture step 6 rely on (V13); any operating-system-managed extended attribute other than `com.apple.provenance`; access-control lists; a Unicode-normalization collision across the copy. §18 (V13–V16) says where each is closed, and P05-TS28 has a Linux case.

#### Restore and purge

**`brot object restore <id>`** (FR-DEL-11). Take the object's lock with `try_lock` (held: `BROT508`). It keys on the object's `held` row; with none, `BROT301`. The identity check must pass, and the item must be in its attempt directory (`BROT509` otherwise; `doctor --fix` reports a missing item, §8.3). A row whose deletion has started (`destroy_started_at`), and a row with an unfinished transfer or restore, refuse with `BROT509`: `doctor --fix` settles them first. Then one transaction writes `restore_started_at`; it refuses with `BROT508` when the original path lies under the roots of an object in `cleaning`, which is the counterpart of step 10a item 2.

- **Same volume** (the item and the original's parent have the same `st_dev`): one exclusive rename from the item path to the original path. `EEXIST`, or a missing parent directory, refuses with `BROT507` and clears `restore_started_at`. An item that is no longer there when the rename runs (`ENOENT`) refuses with `BROT509` and clears `restore_started_at` too, so the marker never stays set over an item that was not renamed. Then one transaction: the row to `restored` with `closed_at`, the object to `active` re-derived (§3.5), and a `restore` action. Then the record and the emptied directories are removed.
- **Across volumes** (a different `st_dev`, or `EXDEV` from the rename): the copy stage in the other direction. "The source" is the central attempt directory.

  | # | Step | On failure |
  |---|---|---|
  | R1 | `restore_started_at` is written (above) | — |
  | R2 | First test the file-system types of both volumes ("Where the copy stage runs"); a type that is not on the list abandons the restore with `BROT509`. A parent directory of the original path that does not exist is found first and is `BROT507`, as in R3. Then the manifest. For a transferred item, `manifest.json` must have the row's `manifest_sha256`. For an item that arrived by rename, brot builds the manifest now, as T1 does, writes and flushes it into the attempt directory, and stores its digest. A `manifest.json` that an earlier attempt of this step left there (after an abandon or a kill) is used when its SHA-256 equals the row's `manifest_sha256`; otherwise it is removed and built again | abandon; `BROT509` |
  | R3 | Create the staging directory `<n>.restoring/` exclusively in the beside-item area of the original's parent, with its own `record.json`; it must be on the mount whose type R2 tested; copy the item into `<n>.restoring/item/<basename>` as T4 does, with the same stability snapshot before and after each read and the same rule for fresh entries; flush as T5; verify against the manifest as T6. A source file whose hash differs from the manifest refuses: the item changed inside quarantine | abandon; `BROT509`, or the refusal's code. A missing parent directory of the original path is `BROT507`, as in a same-volume restore |
  | R4 | Second walk of the source, as T7 | abandon; `BROT509` |
  | R5 | One transaction writes `restore_publish_started_at` | abandon |
  | R6 | **Publish:** exclusive-rename `<n>.restoring/item/<basename>` to the original path, a same-volume rename; flush the original's parent directory. `EEXIST` or a missing parent refuses with `BROT507` | abandon |
  | R7 | Delete the source as T10 does: the same deletion rule, the same fields compared with the values recorded in R3, and the same order (compare, relax, unlink). Then its manifest, record and directories | what is left is recorded in `source_left_path`, as in the transfer |
  | R8 | Close in one transaction: the row to `restored` with `closed_at`; the object to `active` re-derived; a `restore` action. Then remove the staging directory | closed by `doctor --fix` (§8.3) |

  **Abandon,** in this order: clear `restore_publish_started_at`, if it is set, in its own transaction; remove the staging directory; clear `restore_started_at`. The row stays `held` and the central copy is untouched. The order matters: a staging directory without its item must never exist while `restore_publish_started_at` is set, because §8.3 reads that state as a completed publish. A kill at any point of the abandon leaves a state whose §8.3 row finishes the same abandon.

A crashed clean is also ended by `object restore`: for an object in `cleaning` with the lock free and a `pending` row that has no `destroy_started_at` and whose item is in its attempt directory, restore moves the item back with the exclusive rename and releases the claim (with no claim row, `active` with `needs_validation`, as §8.3 says). A `pending` row with `destroy_started_at` refuses with `BROT509`: a `hard` deletion had started, part of the item may be gone, and `doctor --fix` finishes that deletion. Every other `cleaning` object with the lock free (no `pending` row, or the item is not in its attempt directory) refuses with `BROT508`. Both refusals name `doctor --fix`.

**`brot quarantine purge [--older-than D] [<id>…]`.** Without IDs, it acts on each `held` row whose `moved_at` is older than the window, and on every `held` row whose deletion has started (`destroy_started_at`) regardless of age. With IDs, it acts on those objects' `held` rows now, whatever their age; an ID with no `held` row is `BROT301`, a locked one `BROT508`. It never acts on a `pending` row. For each row:
1. take the object's lock with `try_lock` (held: skip and report; the command then exits 1, R6.3);
2. run the identity check, and refuse a row with an unfinished transfer or restore (`BROT509`: skipped and reported, the row unchanged);
3. commit `destroy_started_at`;
4. delete the payload as `hard` does (a mount stops the purge, leaves the remainder, and reports `BROT505`), then the manifest, the record and the directories;
5. in one transaction: the row to `purged` with `closed_at`; the object `cleaned`, unless a registration arrived after the row's `moved_at`, in which case §3.4's revival rule applies to that registration (`active`, with `needs_validation` when it came from a hook); and a `purge` action.

A deletion that fails leaves the row `held` with `destroy_started_at`; every later purge retries it.

**Empty directories.** A brot-owned quarantine directory that holds no item and that no `pending` or `held` row needs is removed. For an attempt directory (`<n>/`, `<n>.incoming/`, `<n>.restoring/`) that means it holds nothing but `record.json`, `manifest.json` and an empty `item/`: brot unlinks the two files and `rmdir`s. An empty `<obj-id>/` is removed with `rmdir`, under that object's lock. A `<machine_id>/` that holds only `area.json` loses the marker and is removed, unless a `pending` or `held` row records that area ID, in `area_id` or in `transfer_area_id`; the check and the removal run under the area-marker lock, held exclusive ("The area-marker lock", above). An empty `.brot-quarantine-<uid>/` is removed; `<db-dir>/quarantine/` is kept. That runs on every exit path of a clean (step 10e), after every restore, purge and transfer, and in every `doctor --fix` run, which also sweeps what a crash left. `rmdir` never removes a directory that is not empty, so an entry of another registry or a stray file is left in place and reported. An emptied quarantine directory therefore never keeps blocking a clean of its parent (step 6d).

### 9.6 Guarantees and limits

Each item says which side of the §9.0 threat model it is on.

What the pipeline guarantees:
- *(In scope.)* No path is deleted or moved unless it was in the step-6a path set and unchanged at step 10b. For `quarantine` and `hard` it is also captured, with the same identity and walk manifest, before anything is deleted.
- *(In scope.)* No refusal deletes anything, and every refusal has a code.
- *(In scope.)* A captured item that was not verified is never purged. Nothing is deleted on the strength of a copy that was not flushed and verified against a manifest written before it: during a transfer or a cross-volume restore one complete copy exists at every moment, and the database says which.
- *(In scope.)* Recovery after a kill reads recorded phase markers; no rule concludes that a step happened, or did not, from the mere presence or absence of a path. Every claim and every row state has a command that ends it (§8.3).
- *(In scope.)* Every commit that a deleted branch, a removed worktree's HEAD or one of its private refs pointed at when brot checked stays reachable under an immutable `refs/brot/backup/…` ref. That holds only for objects the repository holds itself. So before it writes a backup ref, brot walks the whole history of those commits and refuses when any object is missing, and it refuses a shallow repository, one that borrows objects through alternates and one with a grafts file (§6.2, which also says what that test takes as given). Cleaning a worktree never deletes its branch.
- *(In scope.)* Restore never replaces an existing entry. Two registries never share an attempt directory, and two brot processes never work on one object at once.

Losses the owner accepted (decision D-B for the first three; for the copy stage, the owner's decision of 2026-11-14):
- *(Owner-accepted.)* **Files git ignores are deleted with the worktree** (`.env`, build output, a local database). They are not on the remote. The plan lists them first; there is no refusal and no copy.
- *(Owner-accepted.)* **The worktree's own reflog** is deleted with the administrative entry, and with it older versions of amended or reset commits that only the reflog held. The same holds for every other file of the entry that §6.2 gives no other disposition; the last row of the stale-entry table names them.
- *(Owner-accepted.)* **A commit made on a detached HEAD after the backup refs are written,** and before git finishes removing the worktree, is on no ref afterwards. The backup ref holds the HEAD that brot checked.
- *(Owner-accepted.)* **A write by a program that still holds a file open, landing between brot's last comparison of that entry and its deletion,** during a transfer or a restore across volumes, is lost. No comparison can prove that a file is unchanged while another program has it open. brot compares as late as it can (T10, R7), and then deletes.

What it does **not** protect against:
- *(In scope, residual.)* A worktree is removed by git, not captured. What git's own check does not see is deleted when it appears between step 10b and the end of `git worktree remove`: an ignored file, and a private ref created in that window. A modified or untracked file created then makes git refuse.
- *(In scope, residual.)* Under a cleared `dirty-tree` or `submodules` that brot's repeat of step 10b still finds, `git worktree remove --force` refuses nothing: a file created after brot's repeat of step 10b is deleted. With `submodules`, the submodule repositories git keeps under the worktree's administrative entry are deleted too. A commit in one of them that is on no remote-tracking branch of that submodule raises `submodule-unpushed-commits`, the plan lists it, and it is deleted only when the caller names that key. That holds for a live worktree, and for a stale entry too, where brot reads the repositories under the entry's `modules/` directory and also refuses content that is staged and not committed (`dirty-tree`; §6.2 "Stale entry"). What remains is a commit made in a submodule after brot's repeat of step 10b, a commit that only a submodule's reflog held, and what the last row of the stale-entry table names.
- *(In scope, residual.)* brot does not kill its git child when brot itself is killed. A `git worktree remove` that outlives brot runs to its end, so recovery never releases that claim while git still lists the worktree (§8.3). Recovery releases a remote-branch claim only after the push's 120 s time limit has passed since `effect_started_at`; a `git push` that outlived brot and still runs after that can delete the remote branch after the release. The backup ref exists by then.
- *(In scope, residual.)* A process that holds a file open keeps writing to it after a capture: into the quarantined item in `quarantine` mode, lost with it in `hard` mode. During a transfer or a cross-volume restore, a program that changes a file through a memory mapping may not move the file's times before brot's last comparison of that file. The copy stage cannot see such a write, and it is lost with the source. It lands before the last comparison, so the owner's accepted loss above does not cover it; it is a residual. Also lost is a write made while the clock was stepped back, when the step is undone again between two of brot's readings and the write's stamp equals the recorded one (§9.5 "A clock that moves backward"). A file system that is not known to be stamped by the local clock, and a clock that has moved backward, are not on this list any more: both refuse (§9.5 "Where the copy stage runs"). T10 cannot compare every field of an entry that brot's own deletions have already changed: for a directory it has opened, and for the later names of a hard-linked file, a change of mode, owner, attributes or flags alone goes unseen from then until the entry is removed. A change of content is still seen there: a file's size or mtime, a new or missing entry in a directory.
- *(In scope, residual.)* The transfer manifest does not cover inode numbers, ctime, birth time, access time, the layout of a sparse file, macOS access-control lists (V15), or the extended attributes the operating system manages itself (today `com.apple.provenance`; V14). A copied item has new values for the first four, a sparse file is stored in full, an ACL is not carried, and an operating-system attribute has the value the system gives the copy.
- *(In scope, residual.)* Power loss. A drive that reports a flush it did not perform can lose a transferred item between T9 and its real write. A capture rename is flushed before `verified_at` is committed (capture step 6), so a row with `verified_at` does not outlive its rename. The opposite case remains: outside the copy stage SQLite commits with plain `fsync`, which on macOS does not reach the drive, so a commit can be lost while the rename it describes survives. The item then sits in its attempt directory under a row that no longer knows it was moved, or under no row at all. brot never deletes it; `doctor` reports it when a row still names that area; and its `record.json` says where it came from.
- *(In scope, residual.)* In `trash` mode there is no capture: a change between step 10b and `trash::delete` goes to the Trash with the item, and stays recoverable there.
- *(In scope, residual.)* The "commits on a remote" worktree check reads local remote-tracking refs, which can be stale (NFR-2 allows no extra network call). The real guarantee is the backup refs; deleting `refs/brot/backup/*`, or the repository, removes it.
- *(In scope, residual.)* A branch checked out in another worktree after step 10b is still deleted; the backup ref holds its commit. Deleting a local branch also deletes that branch's reflog: the backup ref holds the branch's tip, not the older commits that only its reflog held. `keep`, blockers and registrations are per registry: what another database (`BROT_DB`) protects is unknown to this one.
- *(In scope, residual.)* A backup ref's name holds the object ID and no registry ID. Two registries (`BROT_DB`) that clean branches of one repository can plan the same name `refs/brot/backup/<obj-id>/<k>`. The create-only rule makes the second attempt refuse with `BROT509`. After a kill, though, recovery of the first registry can read the other registry's ref as its own and finish as `cleaned` a branch that still exists (§8.3 "Other claims"). Nothing is deleted, and registering the branch again revives the object.
- *(In scope, residual.)* A `held` item that arrived by rename is not re-verified at restore: content changed inside the quarantine area is restored as it is. A byte-for-byte copy of a quarantine area (a cloned disk) passes the identity check; purging through it deletes the copy's item and leaves the original's unrecorded.
- *(In scope, residual.)* Left for a person, each reported by every `doctor` run with its path: the remainder of a source that could not be fully deleted (`source_left_path`); a directory `git worktree remove` could not finish deleting; a quarantine directory that is not empty and that no live row needs; a remainder purge cannot delete because something blocks it that the deletion rule of §9.5 does not relax (a system-immutable flag, a Linux immutable attribute, an entry owned by another user), which stays `held` and is retried.
- *(In scope, residual.)* A filesystem without an exclusive rename cannot use `quarantine` or `hard` (`BROT509`); `trash` remains on macOS.
- *(In scope, residual.)* A beside-item area is protected from brot only. Deleting it or its volume by other means loses its items (on Linux, a reboot clears a tmpfs `/tmp`); `--assume-lost` then records the loss. The transfer exists to move items out of such places, and it runs only on a file system of its list: until the P05-T01 spike adds Linux names, no transfer runs on Linux, and an item under a tmpfs `/tmp` stays quarantined beside its original.
- *(In scope, residual.)* A hook registration refused while an object is `cleaning` is lost. A worktree or local branch is found again by `doctor --discover` (FR-STAT-3); a file or directory must be registered again.
- *(In scope, residual.)* Retention is not backup: a `held` item is removed by `quarantine purge` after the window.
- *(Out of scope.)* A program that deliberately swaps a ref, a remote's URL or a path between brot's last check and its action: repointing a remote between step 10b and the push; creating a directory at a stale worktree entry's path before `git worktree remove`; replacing a lock file. The design narrows these windows (`option no-deref`, the URL comparison at step 10b, capture-then-verify) but does not close them.
- *(Out of scope.)* A hostile process running as the same user. It can edit the config and the database directly (D-5).

### 9.7 Departures from the requirements

`docs/requirements.md` is unchanged. FR-DEL-14 is followed as written (owner decision D-C). These resolutions depart from a requirement's literal wording:

| Requirement | Literal wording | Design | Why | Status |
|---|---|---|---|---|
| FR-DEL-3a | "only `brot restore` and `brot purge` may remove entries of the quarantine area" | Four more operations remove entries the database records: `object clean --mode hard` deletes the item it has just captured; the copy stage deletes the source of a verified copy and an unfinished copy it abandons; `doctor --fix` finishes a started deletion and removes an unfinished copy; every command removes emptied brot-owned directories (§9.5) | Deleting from the brot-owned location after capture-then-verify, not from the original path, is what makes a swapped path harmless (Codex round 1 #1). FR-DEL-14's "then delete" needs the copy stage's removals. Crash leftovers need an owner (Codex round 2 M3) | approved by the owner, 2026-11-14 |
| FR-DEL-7 | backup ref `refs/brot/backup/<object-id>` | `refs/brot/backup/<object-id>/<k>`, one immutable ref per attempt, created only if absent, recorded with its SHA in the `clean` action; a removed worktree's private refs go under `refs/brot/backup/<object-id>/<k>.private/` (§6.2) | A re-registered object cleaned twice would overwrite the first backup (Codex round 1 #12, second reviewer round 1 B8). Private refs are deleted with the worktree (Codex round 3 B3) | approved by the owner, 2026-11-14 |
| FR-DEL-7 | `git push --delete --force-with-lease=refs/heads/<name>:<sha> <remote> <name>` | `git push --force-with-lease=refs/heads/<name>:<sha> <remote> :refs/heads/<name>`: the full ref name (§6.2) | The short name also matches a same-named tag, which the command deleted once the branch had vanished (second reviewer round 2 B3) | approved by the owner, 2026-11-14 |
| FR-DEL-9 | `--force` and `--force-agent` "both override type-check and sanity-pass refusals" | An override clears only the refusals named with `--override <key>`; eight type-check keys are not overridable (`locked`, `hidden-changes`, `unborn-head`, `operation-in-progress`, `checked-out`, `symbolic-ref`, `partial-clone`, `remote-url`) (§9.2). The reason rule is the requirement's own: `--force-agent` requires `--reason`, a human `--force` does not | One flag cleared refusals the caller never saw and selected `git worktree remove --force` (second reviewer round 1 B3) | owner decision D-D |
| FR-DEL-4 (`worktree`) | refuses on uncommitted or untracked changes and unreachable commits | also refuses on a locked worktree, initialized submodules, hidden index entries, an unborn HEAD, an operation in progress and a repository that does not hold its own complete history (§6.2) | Stricter than the requirement, so not a contradiction; listed for completeness. Ignored files raise no refusal, as the requirement says (owner decision D-B) | no decision needed |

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

Liveness is checked by `doctor`, by `object clean` (§9 step 2f: shown in the plan, never written), and by `session list`. Hooks never check it. `doctor --fix` marks the related objects of presumed-dead sessions `orphaned`. Nothing is auto-cleaned or reassigned. `object adopt` / `session adopt` append `adopt` actions (FR-SES-7).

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
| `brot quarantine list` / `purge [--older-than D] [<id>…]` | Quarantine areas. `list` shows each held item with the area it is in, and any source directory a transfer left (§9.5). With IDs, `purge` purges those objects' held items now | FR-DEL-11, FR-DEL-14 |
| `brot db export [--output-file P]` / `import --file P` / `prune --cleaned-before D` | Backup and pruning. As built (P03): the export is one JSON document (`format = "brot-export"`, `format_version = 1`, `schema_version`, `brot_version`, `exported_at`, `machine_id`, and every table as rows of column → value, so a column no service reads yet still round-trips). `import` loads only into a database whose tables other than `meta` are empty; the export's schema version may be older, back to the oldest version whose rows still fit unchanged (v1, since migrations 2 and 3 add only a trigger and indexes), but never newer; it keeps the target's `meta` and appends an `import` action. `prune` takes objects that are `cleaned` or `gone` with a newest action before the date (no action: not taken), except those a surviving object depends on, those an open `object-cleaned` blocker names, and those with a `pending` or `held` quarantine item; at delete time it also spares any object whose rows changed since the export. A real prune needs `--yes` (else `BROT205`) and an agent or human caller (else `BROT402`), saves a full export to `backups/brot-export-<ts>-<pid>.json` beside the database first, and deletes in one transaction that sets and clears `prune_in_progress`. IDs are never reused: before deleting, prune records the highest ID of `objects`, `blockers`, `sessions`, `registrations`, `notes`, and `action_log` under `meta` keys `id_floor.<table>`, and every insert into those tables assigns `max(MAX(id), floor) + 1`. `import` carries the `id_floor.*` keys (the only `meta` keys it imports); an export without them still loads | NFR-STO-4, 7 |
| `brot doctor [--fix] [--discover] [scope flags]` | Recompute and reconcile; the R9.10 diagnostics command | FR-STAT-3, 9, 10 |
| `brot doctor --fix --assume-lost <id> --reason <text>` | End a claim or held quarantine row that normal recovery cannot (§8.3); `agent`/`human` only | FR-DEL-11, FR-STAT-9 |
| `brot hook <harness> <event>` | Harness entry point; hidden from the top-level command list, documented in `brot help hook` | FR-HOOK-1 |
| `brot config view [--show-origin]` / `validate` | R5.7, R5.8 | NFR-3 |
| `brot completion <shell>` | `clap_complete` (R60) | NFR-4 |

As built (P03), FR-OBJ-5c: `blocker list` (default scope, `--mine`, `--session`, or `--all`) also lists validation work after the blockers. Validation work means objects in the same scope with `needs_validation` set, except `cleaned` or `gone` ones. Output by format:
- table: one object line per object, followed by `auto-detected; verify before cleanup`;
- `-o json`: a `needs_validation` array beside `blockers`, present only when non-empty; each entry is the object's fields plus `"kind": "needs-validation"` and `"label"`;
- `jsonl`: the same entries as lines after the blocker lines, told apart by `kind`;
- `name`: blocker IDs only.

Global flags (R4.1, R4.4, R4.5): `-h/--help`, `-V/--version` (`-o json` gives `{"version","commit","built"}`, T4 DEP-08), `-v/--verbose` (repeatable), `-q/--quiet`, `--debug`, `--config <path>`, `-o/--output table|json|jsonl|name`, `--json`, `--no-input`, `--session <id>`, `--as-human`, `--on-behalf-of user`. Command-local safety flags are `--dry-run`, `-f/--force`, `--force-agent`, `--override`, `--reason`, `-y/--yes`, and `--mode`.

The machine formats `json`, `jsonl`, and `name` are stable within a major version (R7.2, FR-STAT-4). The JSON schemas are `insta` snapshots, so a change shows up in review.

The `table` format replaces every control character in a row by `?`, a newline included (P08-T04): its values (object locators, notes, blocker text and references, registration origins, session IDs, reasons) come from database rows and files, so none can move the cursor or forge a row. `json` and `jsonl` keep the exact values, escaped by the JSON encoder; `name` prints IDs only. The `doctor` table does the same (§10.5).

### 12.1a Command-local flags

Every flag is long-form kebab-case (R3.3). Short letters are only the reserved ones (R3.4). No boolean defaults to true, so no `--no-` negation is needed (R3.6). Repeatable flags take one value per use (R3.7).

| Command | Flag | Type / default | Notes |
|---|---|---|---|
| `object register` | `--type` | `file\|directory\|worktree\|branch\|pr\|cloud\|custom`, required | From P05, refused with `BROT201` when it contradicts the path's type on disk (§9.4) |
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
| `object clean` | `--mode` | `quarantine\|trash\|hard` | Defaults from config (§13). Applies to `file` and `directory` objects only (§9.5) |
| | `--dry-run`, `-y/--yes`, `-f/--force`, `--force-agent`, `--reason <text>`, `--fail-fast` | bool / string | §9 stages 7–9; R6.3. `--reason` is required with `--force-agent` and optional with `--force` (§9.2) |
| | `--override <key>` | repeatable string, `<code>:<reason>` | Names one refusal an override clears; required with `--force` or `--force-agent` (§9.2) |
| `object mark-cleaned` | `--note` | string | — |
| `blocker add` | `--condition`, `--ref`, `--text`, `--base` | §12.1 | `--condition` with `--ref` gives a checked blocker; `--text` gives an agent blocker. As built (P03): references are canonical (FR-OBJ-7). `branch-merged` resolves `--ref` like `object register --type branch` (repository from the cwd, a local branch only) and stores `<ref> at <tip-sha> [(already merged)] into <base> in <common-git-dir>`: the branch must exist, its tip is recorded, and `(already merged)` marks a tip the base already contained when the blocker was added, which also prints a `warning:` line on stderr and a `hints[]` entry `{"kind": "branch-not-ahead", "message": …}` in `blocker add --json`, absent when there is no hint (`-q` drops the stderr line). References without ` at <tip-sha>` still parse and evaluate by ancestry alone; `--base <branch>` (`branch-merged` only) names the base, else git's recorded `refs/remotes/origin/HEAD`, else `BROT201`. The base is resolved once, at add time. `cloud-gone` must be a cloud locator (`BROT201` otherwise) |
| `blocker list` | `--mine`, `--all`, `--session <id>` | scope | — |
| `blocker resolve` | `--note` | string | — |
| `blocker evaluate` | `--session <id>`, `--all`, `--trigger <name>` | scope / enum | `--trigger` is set by the session-start child |
| `doctor` | `--fix`, `--discover`, `--object <id>`, `--session <id>`, `--type <t>`, `--all` | FR-STAT-10 | — |
| | `--assume-lost <id>`, `--reason <text>` | object ID / string | Only with `--fix`; `--reason` required (§8.3) |
| `quarantine purge` | `--older-than <dur>`, `--dry-run`, `-y/--yes`, optional `<id>…` | default = retention | With IDs, the window does not apply to them (§9.5) |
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
| Quarantine | The central area `<db-dir>/quarantine/<machine_id>/…`, beside the database file. An item on another volume is first captured into `<parent>/.brot-quarantine-<uid>/<machine_id>/…` beside it, then copied to the central area (§9.5) |
| Migration backups and locks | beside the database file, by its resolved path (§9 "Identifiers"): `<db-dir>/backups/`, `<db-dir>/migrate.lock`, `<db-dir>/locks/obj_<id>.lock` and `<db-dir>/locks/areas.lock` (§4, §9 step 10a, §9.5). `BROT_DB` moves them, and the central quarantine area, with the database |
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
  - `evaluate.triggers`;
  - `deny.unprotect` (already never read from project config, flags or the environment; rejected, not ignored).
- A project config may not set `recognize.cloud` (as built, P04): a cloned repository may not add recognizers. Such a key is `BROT203`.
- `recognize.file-exclude-prefixes` concatenates across every layer, like `deny.prefixes` (as built, P04), so a project file cannot empty the user's list. Each entry must be an absolute path, `~` or `~/…`; anything else (`$HOME/x`, a relative path, `~other/x`) is `BROT203`, naming the entry.
- **What the deny list protects** (§9 step 6d). Every entry keeps two forms: the written path (after `~` and `$HOME` expansion) and the fully resolved path (`realpath`, final component included). A source matching either form is denied, so `/etc` also matches `/private/etc` on macOS and a symlinked `~/.ssh` matches through its target. Object locators keep their own rule (§2). Besides the FR-DEL-3a defaults, the list always holds the resolved database path (`BROT_DB` or the default) with its `-wal` and `-shm` files, the data dir, `<db-dir>/backups/`, `<db-dir>/locks/` and `<db-dir>/quarantine/`, the config directory and files of every layer (including `BROT_CONFIG` and every project `.brot/`), every path inside a primary repository's git directory, every linked-worktree root below a plan's root, and every directory named `.brot-quarantine-<digits>`. Unprotecting a primary repository root with `deny.unprotect` also unprotects the paths inside its git directory.
- **Mount points** are treated as deny entries: a clean refuses when a root or any entry in its tree, files included, is a mount point by the mount table (`/proc/self/mountinfo` on Linux, `getmntinfo` on macOS), has another `st_dev`, or on Linux another mount ID (`statx` `STATX_MNT_ID`); a same-device bind mount is caught by the table and the mount ID. When the mount table cannot be read, recursive effects refuse. All of these are `BROT505` (§9 step 6c), and no override clears them.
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
quarantine-retention = "14d"         # user/system config only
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
| `BROT103` | 1 | External tool failed (`git`, `gh`, check command), including a local `git` call stopped at its time limit and a `git worktree remove` that left part of its directory (§6.2) |
| `BROT104` | 1 | Config unreadable, or migration backup failed |
| `BROT201` | 2 | Usage or parse error. From P05 also: `--force-agent` without `--reason`, an override flag without a key or with a key that is not overridable (§9.2), and an `object register` whose `--type` contradicts the path's type on disk (§9.4) |
| `BROT202` | 2 | Config does not parse |
| `BROT203` | 2 | Config value invalid or not allowed at that layer |
| `BROT205` | 2 | Consent or a required answer not given: prompting unavailable (`--no-input`, no TTY), or a declined or empty confirmation (§9 stage 9) |
| `BROT301` | 3 | Object, session, or blocker not found; also `object restore`, or `quarantine purge <id>`, on an object with no `held` quarantine row |
| `BROT401` | 4 | `gh` not authenticated |
| `BROT402` | 4 | Trust level not allowed for this action (check command, `--as-human`, `--force` without TTY, `object validate` or unpin from a `hook`/`unattributed` caller, and from P05 `doctor --fix --assume-lost` from one) |
| `BROT501` | 5 | Database schema newer than this binary; also, from P05, a schema behind the binary under a read-only run that may not migrate (`object clean --dry-run`, §9.3). The as-built variant is named `SchemaTooNew` and its hint says "upgrade brot"; P05 gives the behind case its own hint, "run `brot doctor --fix`". The code is not renumbered |
| `BROT502` | 5 | Stored status was stale; corrected (only reported under `--dry-run`), clean refused (FR-OBJ-4c). Also, from P05, an existence that cannot be confirmed (a missing containing directory, §9 step 2b): refused, nothing corrected or written |
| `BROT503` | 5 | Not cleanable: blockers, `needs_validation`, or `keep`; also `object mark-cleaned` finding the object still present (the check is recorded), a pin or unpin from a status that does not allow it (§2), and `object mark-cleaned` on a `keep` object (unpin it first). From P05: a clean of a `quarantined`, `cleaned` or `gone` object and a `mark-cleaned` of a `quarantined` one (§9.4), a clean whose path set holds another registered object that is not `cleaned` or `gone` (§9 step 6e), and `doctor --fix --assume-lost` on an object that normal recovery can end (§8.3) |
| `BROT504` | 5 | Type check refused. Each refusal carries a key (`BROT504:<reason>`); §9.2 lists which keys an override can clear |
| `BROT505` | 5 | Deny list, including a mount point (by the mount table, `st_dev` or mount ID), an unreadable mount table under a recursive effect, a linked worktree below a plan's root, and a brot-owned path (never overridable) |
| `BROT506` | 5 | Sanity pass refused: an escaping symlink (overridable with `BROT506:escaping-symlink`) |
| `BROT507` | 5 | Remote branch moved (fetched head differs from the plan, or the lease failed), or restore target occupied (including a dangling symlink) or its parent directory missing |
| `BROT508` | 5 | Object is being cleaned, restored or purged (its lock is held, or it is `cleaning`), or its cleanability changed between check and claim, or an overlapping object is `cleaning` or being restored, or step 10d found its claim or `pending` row missing (§9 steps 6e, 10a, 10d, §9.4, §9.5) |
| `BROT509` | 5 | Target changed, or could not be bound to its record, between check and act: locator form (step 2a), path set or walk manifest (step 10b), identity after capture (step 10c), a backup ref, HEAD or private ref that moved, a remote URL changed since stage 4, something present at a stale worktree entry's path, a quarantine directory that is not brot's or an attempt directory that already exists, a quarantine directory that fails the identity check, a quarantined item with an unfinished transfer, restore or deletion, a quarantined item that is not in its attempt directory, a restore across volumes from or to a file system that is not on the copy stage's list, an item that differs from its manifest, or a filesystem without an exclusive rename (§9) |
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
| Override surface (§9.2) | An agent override is `--force-agent --override <key>… --reason <text>`; the skill must pass each refusal key it means to clear, as printed by `--dry-run`. Before it clears `dirty-tree`, the skill reads the list of files the plan says will be deleted. |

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
| FR-DEL-7 | §6.2 remote branch, backup refs, and the refusal for a repository that does not hold its own complete history ("Partial clones …"); §9.7 | P05 |
| FR-DEL-8 | §9 stage 9 | P05 |
| FR-DEL-9 | §9 stage 7, §9.2, §9.7 | P05 |
| FR-DEL-10 | §9.5, §13 | P05 |
| FR-DEL-11 | §9.5, §3.2 `quarantine_items` and migration 4, §8.3 recovery | P05 |
| FR-DEL-12 | §9.5 `trash` | P05 |
| FR-DEL-13 | §9.5 `hard` | P05 |
| FR-DEL-14 | §9.5 (`quarantine`, retention, "The transfer", the restore across volumes), §8.3 recovery | P05 |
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
| NFR-2 | §1.2, §5, §9 "Network (NFR-2)" | P03, P05 (enforced by C2, hook tests and P05-TS21) |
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
| V10 | `rustix` exposes the exclusive rename (`renameat2(RENAME_NOREPLACE)` on Linux, `renameatx_np(RENAME_EXCL)` on macOS) through a safe API, and each platform's test filesystem supports it (§9.5). Supported on the two APFS volumes tried on 2026-11-14; Linux not tried | P05-T01 spike, before the capture code. If either is missing, `quarantine` and `hard` refuse with `BROT509` on that platform; no plain-rename fallback |
| V11 | `git fetch --refmap=` by remote name, with the explicit refspec and the options of §6.2, changes no other ref and writes no `FETCH_HEAD` or commit-graph under a user's `fetch.prune=true`, `fetch.writeCommitGraph=true` and extra `remote.<name>.fetch` mappings | Checked once on macOS with Apple git 2.54.0 (§6.2); P05-TS06 real-git test on both CI platforms |
| V12 | On Linux, `/proc/self/mountinfo` plus `statx` `STATX_MNT_ID` detect a same-device bind mount under a root, of a directory or of a single file, and are reachable through `rustix` without `unsafe` (§9 step 6c) | P05-TS03 Linux fixture inside `unshare -Urm`; not yet run |
| V13 | The copy stage's primitives are reachable without `unsafe` on both platforms, through `rustix` and std: extended attributes, file flags (`st_flags` on macOS, `FS_IOC_GETFLAGS` on Linux), `linkat`, times on a symlink, a non-blocking open; and `File::sync_all` on a directory descriptor issues `F_FULLFSYNC` on macOS, for the copy stage and for capture step 6 (§9.5). The system call itself succeeded on a directory descriptor on APFS (2026-11-14) | P05-T01 spike, before the capture and the copy code. An entry that needs a missing primitive refuses the transfer; the item stays held beside its original |
| V14 | Extended attributes that the operating system manages itself. Closed for `com.apple.provenance` on macOS 27.2 (2026-11-14): the system sets it and ignores writes, so it is on the named list the manifest leaves out (§9.5 "Attributes the operating system manages"). Open: any other such attribute on macOS, and `security.*` on Linux | The P05-T01 spike looks for them and adds each to the list by name, with the observation that the system overrides it; P05-TS28 records the behaviour on both CI platforms. An attribute that is not on the list and cannot be copied still stops the transfer, which is the safe direction (the item stays held beside its original) |
| V15 | macOS access-control lists: no safe call to read them is known, so a copied item does not carry them (§9.6) | P05-T01 spike looks for one. If one exists, the ACL joins the manifest; otherwise the limit stays listed |
| V16 | All of §9.5 on Linux: the exclusive rename on tmpfs and ext4, a transfer from a tmpfs `/tmp` to the central area, `fsync`, inode flags. Every observation behind §9.5 was made on macOS, on APFS. No Linux file system is on the copy stage's list, so no transfer runs on Linux yet (§9.5 "Where the copy stage runs") | The P05-T01 spike, which runs before any copy code and on Linux as well as macOS: it verifies each candidate's timestamp tick and clock and adds the name only then. P05-TS28 (Linux case), P05-TS03 (Linux fixture) |
