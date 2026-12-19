-- Migration 15: replace the closed sessions.harness enum CHECK with a
-- structural lowercase-slug CHECK so adding future harnesses does not require
-- another table-rebuild migration. Known-harness validation is enforced at the
-- Rust boundary (Harness::from_str and dbio::check_harness_columns).
-- SQLite cannot alter a table CHECK constraint in place, so rebuild `sessions`
-- following SQLite's documented 12-step table-rebuild procedure (migrate()
-- disables foreign_keys around the migration and this step runs
-- PRAGMA foreign_key_check before committing).
CREATE TABLE sessions_new (
  id                  INTEGER PRIMARY KEY,
  harness             TEXT NOT NULL CHECK (
    length(harness) > 0
    AND harness NOT GLOB '*[^a-z0-9-]*'
    AND substr(harness, 1, 1) GLOB '[a-z0-9]'
    AND substr(harness, length(harness), 1) GLOB '[a-z0-9]'
  ),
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
