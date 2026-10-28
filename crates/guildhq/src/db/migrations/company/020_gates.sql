-- External approval gates (spec §7, docs/approval-gate-interface.md) and the requests sent to them.
CREATE TABLE gates (
    name TEXT PRIMARY KEY,
    url TEXT NOT NULL,
    -- Company secret holding the bearer token.
    token_secret TEXT NOT NULL,
    updated_ms INTEGER NOT NULL
);
CREATE TABLE gate_requests (
    id TEXT PRIMARY KEY,
    gate TEXT NOT NULL,
    gate_id TEXT NOT NULL,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    agent_id TEXT NOT NULL REFERENCES agents(id),
    action TEXT NOT NULL,
    detail TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'pending',
    reason TEXT,
    decidable INTEGER NOT NULL DEFAULT 0,
    -- The credential lives in the secret store under this name until it expires.
    credential_kind TEXT,
    expires_ms INTEGER,
    created_ms INTEGER NOT NULL,
    decided_ms INTEGER
);
CREATE INDEX gate_requests_pending ON gate_requests (state);
