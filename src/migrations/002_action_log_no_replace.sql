-- Migration 2: close the REPLACE hole in action_log's append-only rule.
-- `INSERT OR REPLACE` (and `REPLACE INTO`) removes the conflicting row
-- without firing delete triggers unless recursive_triggers is on, so
-- action_log_no_delete never sees it. Refuse any insert onto an ID that
-- already exists; a plain conflicting INSERT and an UPSERT are refused here
-- too, before their own UNIQUE or UPDATE checks. NEW.id is -1 for an
-- auto-assigned ID in a BEFORE INSERT trigger, so only positive IDs (every
-- ID brot writes) are checked; otherwise one raw row with id -1 would block
-- every later append.
CREATE TRIGGER action_log_no_replace BEFORE INSERT ON action_log
  WHEN NEW.id > 0 AND EXISTS (SELECT 1 FROM action_log WHERE id = NEW.id)
  BEGIN SELECT RAISE(ABORT, 'action_log is append-only'); END;
