-- Migration 14: registration idempotency counters, lifetime generations,
-- monotonic object revision for reconcile CAS guards, and exact-once hook
-- delivery deduplication.
--
-- All new columns are nullable or defaulted so legacy v1-v13 exports import
-- unchanged (`ROWS_FIT_FROM = 1`). All pre-v14 objects start at `lifetime = 1`
-- while pre-v14 registrations remain at `lifetime = 0`, establishing a clean
-- generation boundary so previously revived legacy objects cannot coalesce into
-- pre-clean historical registrations (MA05). The accompanying migration hook
-- rekeys legacy PR locators to the v14 canonical format and merges safe collisions.
ALTER TABLE objects ADD COLUMN revision INTEGER NOT NULL DEFAULT 0
  CHECK (typeof(revision) = 'integer' AND revision >= 0);
ALTER TABLE objects ADD COLUMN lifetime INTEGER NOT NULL DEFAULT 0
  CHECK (typeof(lifetime) = 'integer' AND lifetime >= 0);

UPDATE objects SET lifetime = 1;

ALTER TABLE registrations ADD COLUMN seen_count INTEGER NOT NULL DEFAULT 1
  CHECK (typeof(seen_count) = 'integer' AND seen_count >= 1);
ALTER TABLE registrations ADD COLUMN last_seen_at TEXT;
ALTER TABLE registrations ADD COLUMN lifetime INTEGER NOT NULL DEFAULT 0
  CHECK (typeof(lifetime) = 'integer' AND lifetime >= 0);

ALTER TABLE hook_events ADD COLUMN delivery_key TEXT;
CREATE UNIQUE INDEX hook_events_delivery_key
  ON hook_events(delivery_key)
  WHERE delivery_key IS NOT NULL;
