-- Migration 4 (P05): the claim table of the clean pipeline, the identity and
-- phase-marker columns of quarantine_items, and the one-live index. Exactly
-- the block of design §3.2 "Migration 4".
CREATE TABLE clean_claims (         -- §9 step 10a; one row per object in `cleaning`
  object_id    INTEGER PRIMARY KEY REFERENCES objects(id),
  leader_id    INTEGER NOT NULL REFERENCES objects(id),  -- the object named on the command line (its own ID for that object); claim group, §9 step 10a
  prior_status TEXT NOT NULL CHECK (prior_status IN ('active','ready','gone')),  -- restored by a release; 'gone' only for a stale worktree entry
  prior_reason TEXT NOT NULL,
  session_id   INTEGER REFERENCES sessions(id),     -- the claiming session; NULL for human / unattributed
  mode         TEXT CHECK (mode IN ('quarantine','trash','hard')),  -- NULL for types without a delete mode
  backup_ref   TEXT,                -- the planned refs/brot/backup/<obj-id>/<k>, for git types (§6.2)
  effect_started_at TEXT,           -- phase marker: before `git worktree remove` or `trash::delete` (§9 step 10c)
  created_at   TEXT NOT NULL
) STRICT;

-- Identity of the quarantine directory (§9.5 "Identity check").
ALTER TABLE quarantine_items ADD COLUMN attempt_token TEXT;  -- random; also in the attempt directory's record.json
ALTER TABLE quarantine_items ADD COLUMN area_id       TEXT;  -- the ID in the area.json of the area that holds the item
-- Phase markers (§8.3). Each is committed in its own transaction before the step it permits.
ALTER TABLE quarantine_items ADD COLUMN capture_started_at TEXT;  -- before the capture rename
ALTER TABLE quarantine_items ADD COLUMN verified_at        TEXT;  -- after the post-capture verification; only a row with it is ever 'held'
ALTER TABLE quarantine_items ADD COLUMN destroy_started_at TEXT;  -- before the first deletion of `hard` mode or of a purge
ALTER TABLE quarantine_items ADD COLUMN restore_started_at TEXT;  -- before a restore's rename

-- One live quarantine row per object (§9 step 10a).
CREATE UNIQUE INDEX quarantine_items_one_live
  ON quarantine_items(object_id) WHERE state IN ('pending','held');
