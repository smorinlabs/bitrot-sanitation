-- Migration 8 (P28): track Git backup refs created during worktree and
-- branch cleans so `quarantine list` surfaces them, `object restore`
-- updates them, and `quarantine purge` deletes them on the unified
-- retention window (`delete.quarantine-retention`).
CREATE TABLE backup_refs (
  id                 INTEGER PRIMARY KEY,
  object_id          INTEGER NOT NULL REFERENCES objects(id),
  quarantine_item_id INTEGER REFERENCES quarantine_items(id),
  repo_common_dir    TEXT NOT NULL,
  ref_name           TEXT NOT NULL,
  sha                TEXT NOT NULL,
  created_at         TEXT NOT NULL,
  state              TEXT NOT NULL DEFAULT 'held' CHECK (state IN ('held','restored','purged')),
  closed_at          TEXT
) STRICT;

CREATE INDEX backup_refs_object_state ON backup_refs (object_id, state);
CREATE INDEX backup_refs_quarantine_item ON backup_refs (quarantine_item_id);
CREATE INDEX backup_refs_state_created ON backup_refs (state, created_at);
