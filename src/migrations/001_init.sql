-- Migration 1 (P02-T01): every table, trigger, and index in design §3.2–§3.3.

CREATE TABLE meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
) STRICT;

CREATE TABLE sessions (
  id                  INTEGER PRIMARY KEY,
  harness             TEXT NOT NULL CHECK (harness IN ('claude-code','codex','opencode','muse','other')),
  harness_session_id  TEXT NOT NULL,
  start_cwd           TEXT,
  start_source        TEXT CHECK (start_source IN ('startup','resume','clear','compact','fork','subagent','unknown')),
  transcript_path     TEXT,
  harness_pid         INTEGER,
  harness_pid_started TEXT,
  liveness            TEXT NOT NULL DEFAULT 'active' CHECK (liveness IN ('active','ended','presumed-dead')),
  liveness_checked_at TEXT,
  end_reason          TEXT,
  started_at          TEXT NOT NULL,
  ended_at            TEXT,
  last_event_at       TEXT,
  last_fyi_at         TEXT,
  UNIQUE (harness, harness_session_id)
) STRICT;

CREATE TABLE session_links (
  src         INTEGER NOT NULL REFERENCES sessions(id),
  dst         INTEGER NOT NULL REFERENCES sessions(id),
  kind        TEXT NOT NULL CHECK (kind IN ('continues','forked_from','spawned')),
  link_source TEXT NOT NULL CHECK (link_source IN ('hook','inferred','human')),
  rule        TEXT NOT NULL,
  created_at  TEXT NOT NULL,
  PRIMARY KEY (src, dst, kind),
  CHECK (src <> dst)
) STRICT;

CREATE TABLE objects (
  id                 INTEGER PRIMARY KEY,
  type               TEXT NOT NULL,
  subtype            TEXT,
  locator_key        TEXT NOT NULL,
  locator_json       TEXT NOT NULL,
  status             TEXT NOT NULL CHECK (status IN ('active','blocked','ready','cleaning','quarantined','cleaned','gone','keep')),
  orphaned           INTEGER NOT NULL DEFAULT 0 CHECK (orphaned IN (0,1)),
  needs_validation   INTEGER NOT NULL DEFAULT 0 CHECK (needs_validation IN (0,1)),
  status_checked_at  TEXT NOT NULL,
  status_reason      TEXT NOT NULL,
  delete_command     TEXT,
  check_command      TEXT,
  check_timeout_ms   INTEGER,
  created_at         TEXT NOT NULL,
  updated_at         TEXT NOT NULL,
  UNIQUE (type, locator_key)
) STRICT;

CREATE TABLE registrations (
  id          INTEGER PRIMARY KEY,
  object_id   INTEGER NOT NULL REFERENCES objects(id),
  session_id  INTEGER REFERENCES sessions(id),
  source      TEXT NOT NULL CHECK (source IN ('human','agent-requested','agent','hook','unattributed')),
  origin      TEXT NOT NULL,
  created_at  TEXT NOT NULL
) STRICT;

CREATE TABLE notes (
  id INTEGER PRIMARY KEY, object_id INTEGER NOT NULL REFERENCES objects(id),
  session_id INTEGER REFERENCES sessions(id), body TEXT NOT NULL, created_at TEXT NOT NULL
) STRICT;

CREATE TABLE object_links (
  src INTEGER NOT NULL REFERENCES objects(id), dst INTEGER NOT NULL REFERENCES objects(id),
  kind TEXT NOT NULL CHECK (kind = 'depends_on'), created_at TEXT NOT NULL,
  PRIMARY KEY (src, dst, kind), CHECK (src <> dst)
) STRICT;

CREATE TABLE blockers (
  id                  INTEGER PRIMARY KEY,
  object_id           INTEGER NOT NULL REFERENCES objects(id),
  kind                TEXT NOT NULL CHECK (kind IN ('checked','agent')),
  condition           TEXT,
  reference           TEXT,
  text                TEXT,
  state               TEXT NOT NULL DEFAULT 'open' CHECK (state IN ('open','satisfied','resolved')),
  last_result         TEXT CHECK (last_result IN ('true','false','unknown')),
  last_evaluated_at   TEXT,
  created_by_session  INTEGER REFERENCES sessions(id),
  resolved_by_session INTEGER REFERENCES sessions(id),
  resolved_note       TEXT,
  created_at TEXT NOT NULL, resolved_at TEXT,
  CHECK (kind = 'agent' OR (condition IS NOT NULL AND reference IS NOT NULL))
) STRICT;

CREATE TABLE quarantine_items (
  id INTEGER PRIMARY KEY, object_id INTEGER NOT NULL REFERENCES objects(id),
  original_path TEXT NOT NULL, quarantine_path TEXT NOT NULL,
  method TEXT NOT NULL CHECK (method IN ('rename','copy-verify-delete')),
  state TEXT NOT NULL CHECK (state IN ('pending','held','abandoned','restored','purged')),
  created_at TEXT NOT NULL,
  moved_at TEXT, closed_at TEXT
) STRICT;

CREATE TABLE hook_events (
  id INTEGER PRIMARY KEY, session_id INTEGER REFERENCES sessions(id),
  harness TEXT NOT NULL, event TEXT NOT NULL, outcome TEXT NOT NULL CHECK (outcome IN ('ok','ignored','error')),
  plugin_version TEXT, received_at TEXT NOT NULL
) STRICT;

CREATE TABLE action_log (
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
  detail       TEXT NOT NULL DEFAULT '{}'
) STRICT;

CREATE TRIGGER action_log_no_update BEFORE UPDATE ON action_log
  BEGIN SELECT RAISE(ABORT, 'action_log is append-only'); END;
CREATE TRIGGER action_log_no_delete BEFORE DELETE ON action_log
  WHEN (SELECT value FROM meta WHERE key = 'prune_in_progress') IS NULL
  BEGIN SELECT RAISE(ABORT, 'action_log is append-only'); END;

CREATE INDEX registrations_object ON registrations(object_id);
CREATE INDEX action_log_session_object ON action_log(session_id, object_id);
CREATE INDEX action_log_object_ts ON action_log(object_id, ts);
CREATE INDEX blockers_object_state ON blockers(object_id, state);
CREATE INDEX session_links_src_kind ON session_links(src, kind);
CREATE INDEX objects_status ON objects(status);

-- FR-HOOK-5b: a UUIDv4 from SQLite's CSPRNG (version nibble 4, variant 8–b).
INSERT INTO meta (key, value) VALUES ('machine_id',
  lower(hex(randomblob(4))) || '-' ||
  lower(hex(randomblob(2))) || '-' ||
  '4' || substr(lower(hex(randomblob(2))), 2) || '-' ||
  substr('89ab', 1 + abs(random() % 4), 1) || substr(lower(hex(randomblob(2))), 2) || '-' ||
  lower(hex(randomblob(6))));
INSERT INTO meta (key, value) VALUES ('created_at', strftime('%Y-%m-%dT%H:%M:%fZ', 'now'));
