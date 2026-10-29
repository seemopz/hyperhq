-- A manager agent's plan of sub-tasks, waiting for a person's approval (spec §4 "plan approval").
CREATE TABLE plans (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    agent_id TEXT NOT NULL REFERENCES agents(id),
    run_id TEXT,
    summary TEXT NOT NULL,
    -- JSON: [{title, description, assignee_agent_id, assignee_user_id, after: [step index]}]
    steps TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    reason TEXT,
    decided_by TEXT,
    created_ms INTEGER NOT NULL,
    decided_ms INTEGER
);
CREATE INDEX plans_task ON plans (task_id, created_ms);
