-- Migration 3: index every foreign-key child column that points at a table
-- `db prune` deletes from. Deleting a parent row makes SQLite check each
-- child table for rows that still refer to it; without an index on the
-- child column that check scans the table, once per deleted row, and a
-- prune of N objects among N survivors does quadratic work while holding
-- the write lock. registrations, blockers, and action_log already have
-- indexes that start with object_id, and object_links(src) is covered by
-- its primary key.
CREATE INDEX notes_object_id ON notes(object_id);
CREATE INDEX object_links_dst ON object_links(dst);
CREATE INDEX quarantine_items_object_id ON quarantine_items(object_id);
