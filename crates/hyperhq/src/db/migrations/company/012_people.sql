ALTER TABLE members ADD COLUMN reports_to TEXT;
ALTER TABLE tasks ADD COLUMN assignee_user_id TEXT;
-- An agent's task for a person waits here until a person approves it (spec §4, review before delivery).
ALTER TABLE tasks ADD COLUMN held INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tasks ADD COLUMN reminded_before INTEGER NOT NULL DEFAULT 0;
ALTER TABLE tasks ADD COLUMN reminded_due INTEGER NOT NULL DEFAULT 0;
CREATE INDEX tasks_user ON tasks(assignee_user_id);
-- NULL: for everyone who may act on it; else for that person.
ALTER TABLE inbox ADD COLUMN user_id TEXT;
