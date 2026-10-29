-- Mail an agent wants to send (spec §7 hard lock): a draft until a person sends or discards it.
CREATE TABLE mails (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    agent_id TEXT NOT NULL REFERENCES agents(id),
    recipients TEXT NOT NULL,
    subject TEXT NOT NULL,
    body TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'draft',
    error TEXT,
    decided_by TEXT,
    created_ms INTEGER NOT NULL,
    decided_ms INTEGER
);
