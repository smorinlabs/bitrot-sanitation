-- Migration 7 (P23): allow 'archive', 'backup-ref', and 'close' in
-- clean_claims.mode CHECK constraint.
-- SQLite cannot alter a table CHECK constraint in place, so rebuild
-- `clean_claims` following SQLite's documented 12-step table-rebuild
-- procedure (migrate() disables foreign_keys around the migration and this
-- step runs PRAGMA foreign_key_check before committing).
CREATE TABLE clean_claims_new (
  object_id         INTEGER PRIMARY KEY REFERENCES objects(id),
  leader_id         INTEGER NOT NULL REFERENCES objects(id),
  prior_status      TEXT NOT NULL CHECK (prior_status IN ('active','ready','gone')),
  prior_reason      TEXT NOT NULL,
  session_id        INTEGER REFERENCES sessions(id),
  mode              TEXT CHECK (mode IN ('quarantine','trash','hard','archive','backup-ref','close')),
  backup_ref        TEXT,
  effect_started_at TEXT,
  created_at        TEXT NOT NULL
) STRICT;

INSERT INTO clean_claims_new (
  object_id, leader_id, prior_status, prior_reason, session_id,
  mode, backup_ref, effect_started_at, created_at
)
SELECT
  object_id, leader_id, prior_status, prior_reason, session_id,
  mode, backup_ref, effect_started_at, created_at
FROM clean_claims;

DROP TABLE clean_claims;
ALTER TABLE clean_claims_new RENAME TO clean_claims;
