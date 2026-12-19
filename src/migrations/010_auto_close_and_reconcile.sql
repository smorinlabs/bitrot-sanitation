-- Migration 10: auto-close provenance/bypass metadata on `objects`, and wider
-- `action_log.action` CHECK constraint for `clean-hook`, `reconcile`,
-- `reconcile-verify`, and `reconcile-reopen`.
--
-- All new columns on `objects` are nullable or defaulted so legacy v1-v9
-- exports import unchanged (`ROWS_FIT_FROM = 1`).
ALTER TABLE objects ADD COLUMN close_verified TEXT
  CHECK (close_verified IN ('verified','unverified'));
ALTER TABLE objects ADD COLUMN close_rule TEXT;
ALTER TABLE objects ADD COLUMN close_prior_status TEXT
  CHECK (close_prior_status IN ('active','blocked','ready','cleaning','quarantined','cleaned','gone','keep'));
ALTER TABLE objects ADD COLUMN close_bypass INTEGER NOT NULL DEFAULT 0
  CHECK (close_bypass IN (0,1));

CREATE INDEX objects_close_unverified
  ON objects(status, close_verified, updated_at);
CREATE INDEX objects_close_bypass
  ON objects(close_bypass, updated_at);

-- SQLite cannot alter a table CHECK constraint in place, so rebuild
-- `action_log` following SQLite's documented 12-step table-rebuild procedure
-- (migrate() disables foreign_keys around the migration and runs
-- PRAGMA foreign_key_check before committing), recreating all append-only
-- triggers (migrations 1 & 2) and indexes (migrations 1 & 5).
CREATE TABLE action_log_new (
  id           INTEGER PRIMARY KEY,
  ts           TEXT NOT NULL,
  action       TEXT NOT NULL CHECK (action IN (
                 'register','update','link','note','blocker-add','blocker-resolve','blocker-evaluate',
                 'validate','clean','clean-manual','clean-hook','restore','purge','adopt','override',
                 'check-run','doctor','doctor-fix','reconcile','reconcile-verify','reconcile-reopen',
                 'import','prune')),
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

INSERT INTO action_log_new (
  id, ts, action, object_id, session_id, harness, trust, hostname,
  machine_id, os_user, brot_version, detail
)
SELECT
  id, ts, action, object_id, session_id, harness, trust, hostname,
  machine_id, os_user, brot_version, detail
FROM action_log;

DROP TABLE action_log;
ALTER TABLE action_log_new RENAME TO action_log;

CREATE TRIGGER action_log_no_update BEFORE UPDATE ON action_log
  BEGIN SELECT RAISE(ABORT, 'action_log is append-only'); END;
CREATE TRIGGER action_log_no_delete BEFORE DELETE ON action_log
  WHEN (SELECT value FROM meta WHERE key = 'prune_in_progress') IS NULL
  BEGIN SELECT RAISE(ABORT, 'action_log is append-only'); END;
CREATE TRIGGER action_log_no_replace BEFORE INSERT ON action_log
  WHEN NEW.id > 0 AND EXISTS (SELECT 1 FROM action_log WHERE id = NEW.id)
  BEGIN SELECT RAISE(ABORT, 'action_log is append-only'); END;

CREATE INDEX action_log_session_object ON action_log(session_id, object_id);
CREATE INDEX action_log_object_ts ON action_log(object_id, ts);
CREATE INDEX action_log_action_id ON action_log(action, id);
