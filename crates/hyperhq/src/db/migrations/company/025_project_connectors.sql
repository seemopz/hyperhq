-- Connectors every run on a task of the project gets, on top of the agent's own (spec §4).
ALTER TABLE projects ADD COLUMN connectors TEXT NOT NULL DEFAULT '[]';
