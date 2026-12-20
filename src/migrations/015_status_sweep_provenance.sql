-- Migration 15: explicit validation provenance, git creation commit SHA,
-- repository common dir, and creation-proving hook marker on `objects` (P36).
--
-- Strictly additive nullable/defaulted columns so legacy v1-v14 exports import
-- unchanged (`ROWS_FIT_FROM = 1`).
ALTER TABLE objects ADD COLUMN validation_reason TEXT
  CHECK (validation_reason IN ('hook-capture','unattributed','imported','recovered','revived'));
ALTER TABLE objects ADD COLUMN creation_sha TEXT;
ALTER TABLE objects ADD COLUMN repo_common_dir TEXT;
ALTER TABLE objects ADD COLUMN creation_proving INTEGER NOT NULL DEFAULT 0
  CHECK (creation_proving IN (0,1));

CREATE INDEX objects_repo_common_dir ON objects(repo_common_dir);
