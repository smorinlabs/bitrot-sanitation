-- Migration 5 (P09 review m1): an index that makes `newest_action(kind)`
-- (`WHERE action = ? ORDER BY id DESC LIMIT 1`) a seek. Every object
-- summary asks for the newest `import`; with no import in the database the
-- query scanned the whole action log, on every registration write (the hook
-- included), listing and view.
CREATE INDEX action_log_action_id ON action_log(action, id);
