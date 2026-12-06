-- Kept results now move with a task to its new project. Those of tasks moved earlier still lie in
-- the old project's folder: the next start moves them once (meta `results_relocate_pending`).
INSERT INTO meta(key, value) VALUES('results_relocate_pending', '1') ON CONFLICT(key) DO NOTHING;
