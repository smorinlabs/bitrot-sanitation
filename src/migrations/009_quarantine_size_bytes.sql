-- Migration 9 (P29): record quarantined payload byte size on quarantine_items
-- for fast (<1 ms) quarantine summary queries and oldest-first size-cap
-- eviction. Nullable so legacy v1-v8 rows import unchanged.
ALTER TABLE quarantine_items ADD COLUMN size_bytes INTEGER;

-- Covers `WHERE state = 'held'` summary queries and oldest-first `moved_at`
-- eviction without scanning historical purged/restored/abandoned rows.
CREATE INDEX quarantine_items_state_moved
  ON quarantine_items(state, moved_at);
