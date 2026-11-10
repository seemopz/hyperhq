CREATE TABLE routines (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    cron TEXT,
    task_title TEXT NOT NULL,
    task_description TEXT NOT NULL DEFAULT '',
    assignee_agent_id TEXT REFERENCES agents(id),
    project_id TEXT REFERENCES projects(id),
    overlap TEXT NOT NULL DEFAULT 'skip' CHECK (overlap IN ('skip', 'queue', 'parallel')),
    -- sha256 of the webhook token; NULL = no webhook (the default, spec §6.6).
    webhook_hash TEXT,
    enabled INTEGER NOT NULL DEFAULT 1,
    next_fire_ms INTEGER,
    last_fired_ms INTEGER,
    created_ms INTEGER NOT NULL,
    department_id TEXT NOT NULL REFERENCES departments(id)
);
ALTER TABLE tasks ADD COLUMN routine_id TEXT REFERENCES routines(id);
