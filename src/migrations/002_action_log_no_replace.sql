-- Migration 2: close the REPLACE hole in action_log's append-only rule.
-- `INSERT OR REPLACE` (and `REPLACE INTO`) removes the conflicting row
-- without firing delete triggers unless recursive_triggers is on, so
-- action_log_no_delete never sees it. Refuse any insert onto an ID that
-- already exists; a plain conflicting INSERT and an UPSERT are refused here
-- too, before their own UNIQUE or UPDATE checks.
CREATE TRIGGER action_log_no_replace BEFORE INSERT ON action_log
  WHEN EXISTS (SELECT 1 FROM action_log WHERE id = NEW.id)
  BEGIN SELECT RAISE(ABORT, 'action_log is append-only'); END;
