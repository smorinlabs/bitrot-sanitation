-- Migration 13: registration idempotency counters, monotonic object revision
-- for reconcile CAS guards, and exact-once hook delivery deduplication.
--
-- All new columns are nullable or defaulted so legacy v1-v12 exports import
-- unchanged (`ROWS_FIT_FROM = 1`). The accompanying migration hook rekeys
-- legacy PR locators to the v13 canonical format and merges safe collisions.
ALTER TABLE objects ADD COLUMN revision INTEGER NOT NULL DEFAULT 0
  CHECK (revision >= 0);

ALTER TABLE registrations ADD COLUMN seen_count INTEGER NOT NULL DEFAULT 1
  CHECK (seen_count >= 1);
ALTER TABLE registrations ADD COLUMN last_seen_at TEXT;

ALTER TABLE hook_events ADD COLUMN delivery_key TEXT;
CREATE UNIQUE INDEX hook_events_delivery_key
  ON hook_events(delivery_key)
  WHERE delivery_key IS NOT NULL;
