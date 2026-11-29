-- The remote runner a run went to (mac remote runner design 2026-11-20); NULL for runs on the
-- server. A runner may report and upload only for its own runs.
ALTER TABLE runs ADD COLUMN runner TEXT;
