-- An archived project is hidden and takes no new work; NULL: active.
ALTER TABLE projects ADD COLUMN archived_ms INTEGER;
