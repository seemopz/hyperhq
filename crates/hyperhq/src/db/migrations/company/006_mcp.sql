ALTER TABLE runs ADD COLUMN token_hash TEXT;
-- A report the agent chose with the `report` tool; replaces the final result text in the thread.
ALTER TABLE runs ADD COLUMN agent_report TEXT;
CREATE INDEX runs_token ON runs(token_hash);

ALTER TABLE tasks ADD COLUMN created_by_kind TEXT;
ALTER TABLE tasks ADD COLUMN created_by_id TEXT;

CREATE TABLE approvals (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    agent_id TEXT NOT NULL REFERENCES agents(id),
    run_id TEXT,
    key TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    input TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('pending', 'allowed', 'denied')),
    reason TEXT,
    created_ms INTEGER NOT NULL,
    decided_by TEXT,
    decided_ms INTEGER,
    UNIQUE (task_id, key)
);

CREATE TABLE proposals (
    id TEXT PRIMARY KEY,
    agent_id TEXT NOT NULL REFERENCES agents(id),
    target_agent_id TEXT REFERENCES agents(id),
    body TEXT NOT NULL,
    reason TEXT NOT NULL,
    task_id TEXT,
    status TEXT NOT NULL CHECK (status IN ('pending', 'applied', 'rejected')),
    created_ms INTEGER NOT NULL,
    decided_by TEXT,
    decided_ms INTEGER
);
