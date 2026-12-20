-- Migration 16 (ADR-0001 §2.4):
--   1. Rebuild `objects` without table-wide `UNIQUE(type, locator_key)`, retiring
--      persisted `'ready'` from `objects.status` (while `close_prior_status`
--      continues accepting historical `'ready'`), adding the 7 three-plane
--      columns with the M6 three-valued-logic CHECK, preserving all existing
--      indexes, and adding `objects_live_locator`, `objects_locator_history`,
--      `objects_unverified_absent`, and `objects_live_status`.
--   2. Add nullable `backup_refs.restore_started_at` for atomic restore
--      reservation across all 5 restore variants.
--   3. Rebuild `sessions` with open-ended validated `harness TEXT` and nullable
--      `instance_id TEXT` plus `sessions_instance_cwd` partial index.
--
-- `migrate()` disables `foreign_keys` around this migration and runs
-- `PRAGMA foreign_key_check` before commit. The accompanying Rust hook
-- `migrate_v16_sqlite` backfills the 3 planes, recovers unverified-close
-- validation provenance, splits post-hold quarantine registrations and unlinked
-- held backup-ref generations, and recomputes derived `status` and
-- `status_reason`.

CREATE TABLE objects_new (
  id                   INTEGER PRIMARY KEY,
  type                 TEXT NOT NULL,
  subtype              TEXT,
  locator_key          TEXT NOT NULL,
  locator_json         TEXT NOT NULL,
  status               TEXT NOT NULL CHECK (status IN ('active','blocked','cleaning','quarantined','cleaned','gone','keep')),
  orphaned             INTEGER NOT NULL DEFAULT 0 CHECK (orphaned IN (0,1)),
  needs_validation     INTEGER NOT NULL DEFAULT 0 CHECK (needs_validation IN (0,1)),
  status_checked_at    TEXT NOT NULL,
  status_reason        TEXT NOT NULL,
  delete_command       TEXT,
  check_command        TEXT,
  check_timeout_ms     INTEGER,
  created_at           TEXT NOT NULL,
  updated_at           TEXT NOT NULL,
  close_verified       TEXT CHECK (close_verified IN ('verified','unverified')),
  close_rule           TEXT,
  close_prior_status   TEXT CHECK (close_prior_status IN ('active','blocked','ready','cleaning','quarantined','cleaned','gone','keep')),
  close_bypass         INTEGER NOT NULL DEFAULT 0 CHECK (close_bypass IN (0,1)),
  revision             INTEGER NOT NULL DEFAULT 0 CHECK (typeof(revision) = 'integer' AND revision >= 0),
  lifetime             INTEGER NOT NULL DEFAULT 0 CHECK (typeof(lifetime) = 'integer' AND lifetime >= 0),
  validation_reason    TEXT CHECK (validation_reason IN ('hook-capture','unattributed','imported','recovered','revived')),
  creation_sha         TEXT,
  repo_common_dir      TEXT,
  creation_proving     INTEGER NOT NULL DEFAULT 0 CHECK (creation_proving IN (0,1)),
  intent               TEXT NOT NULL DEFAULT 'ephemeral' CHECK (intent IN ('ephemeral', 'pinned')),
  observed_state       TEXT NOT NULL DEFAULT 'unknown' CHECK (observed_state IN ('exists', 'absent', 'unknown')),
  observed_confidence  TEXT CHECK (
                         (observed_state = 'unknown' AND observed_confidence IS NULL)
                         OR (observed_state IN ('exists', 'absent')
                             AND observed_confidence IS NOT NULL
                             AND observed_confidence IN ('verified', 'unverified'))
                       ),
  observed_fingerprint TEXT,
  observed_reason      TEXT,
  observed_at          TEXT,
  ledger_state         TEXT NOT NULL DEFAULT 'none' CHECK (ledger_state IN ('none', 'claiming', 'restoring', 'quarantined', 'disposed', 'abandoned'))
) STRICT;

INSERT INTO objects_new (
  id, type, subtype, locator_key, locator_json, status, orphaned,
  needs_validation, status_checked_at, status_reason, delete_command,
  check_command, check_timeout_ms, created_at, updated_at,
  close_verified, close_rule, close_prior_status, close_bypass,
  revision, lifetime, validation_reason, creation_sha, repo_common_dir,
  creation_proving
)
SELECT
  id, type, subtype, locator_key, locator_json,
  CASE WHEN status = 'ready' THEN 'active' ELSE status END,
  orphaned, needs_validation, status_checked_at, status_reason, delete_command,
  check_command, check_timeout_ms, created_at, updated_at,
  close_verified, close_rule, close_prior_status, close_bypass,
  revision, lifetime, validation_reason, creation_sha, repo_common_dir,
  creation_proving
FROM objects;

DROP TABLE objects;
ALTER TABLE objects_new RENAME TO objects;

CREATE INDEX objects_status ON objects(status);
CREATE INDEX objects_close_unverified
  ON objects(status, close_verified, updated_at);
CREATE INDEX objects_close_bypass
  ON objects(close_bypass, updated_at);
CREATE INDEX objects_repo_common_dir ON objects(repo_common_dir);

CREATE UNIQUE INDEX objects_live_locator
  ON objects(type, locator_key)
  WHERE status NOT IN ('cleaned', 'gone', 'quarantined');
CREATE INDEX objects_locator_history
  ON objects(type, locator_key, id DESC);
CREATE INDEX objects_unverified_absent
  ON objects(observed_state, observed_confidence, updated_at)
  WHERE observed_state = 'absent' AND observed_confidence = 'unverified' AND ledger_state = 'none';
CREATE INDEX objects_live_status
  ON objects(status, type)
  WHERE status NOT IN ('cleaned', 'gone', 'quarantined');

ALTER TABLE backup_refs ADD COLUMN restore_started_at TEXT;

CREATE TABLE sessions_new (
  id                  INTEGER PRIMARY KEY,
  harness             TEXT NOT NULL CHECK (length(trim(harness)) > 0 AND harness = trim(harness)),
  harness_session_id  TEXT NOT NULL,
  instance_id         TEXT,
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

INSERT INTO sessions_new (
  id, harness, harness_session_id, start_cwd, start_source, transcript_path,
  harness_pid, harness_pid_started, liveness, liveness_checked_at, end_reason,
  started_at, ended_at, last_event_at, last_fyi_at
)
SELECT
  id, harness, harness_session_id, start_cwd, start_source, transcript_path,
  harness_pid, harness_pid_started, liveness, liveness_checked_at, end_reason,
  started_at, ended_at, last_event_at, last_fyi_at
FROM sessions;

DROP TABLE sessions;
ALTER TABLE sessions_new RENAME TO sessions;

CREATE INDEX sessions_instance_cwd
  ON sessions(harness, instance_id, start_cwd, liveness)
  WHERE instance_id IS NOT NULL;
