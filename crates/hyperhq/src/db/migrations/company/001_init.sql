CREATE TABLE agents (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    model TEXT NOT NULL,
    effort TEXT NOT NULL,
    prompt TEXT NOT NULL,
    config TEXT NOT NULL,
    created_ms INTEGER NOT NULL
);

CREATE TABLE tasks (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('open', 'in_progress', 'in_review', 'done', 'blocked', 'cancelled')),
    assignee_agent_id TEXT REFERENCES agents(id),
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
);

CREATE TABLE comments (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES tasks(id),
    author_kind TEXT NOT NULL CHECK (author_kind IN ('human', 'agent', 'system')),
    author_id TEXT,
    body TEXT NOT NULL,
    created_ms INTEGER NOT NULL
);
CREATE INDEX comments_task ON comments(task_id, created_ms);

CREATE TABLE runs (
    id TEXT PRIMARY KEY,
    agent_id TEXT NOT NULL REFERENCES agents(id),
    task_id TEXT REFERENCES tasks(id),
    kind TEXT NOT NULL CHECK (kind IN ('task', 'chat')),
    trigger TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('queued', 'running', 'finished')),
    attempt INTEGER NOT NULL DEFAULT 1,
    not_before_ms INTEGER NOT NULL,
    started_ms INTEGER,
    ended_ms INTEGER,
    pid INTEGER,
    exit_code INTEGER,
    signal INTEGER,
    outcome TEXT,
    outcome_detail TEXT,
    briefing_bytes INTEGER,
    usage TEXT,
    report TEXT,
    created_ms INTEGER NOT NULL
);
CREATE INDEX runs_status ON runs(status, not_before_ms);
CREATE INDEX runs_agent_task ON runs(agent_id, task_id, created_ms);

CREATE TABLE run_events (
    run_id TEXT NOT NULL REFERENCES runs(id),
    seq INTEGER NOT NULL,
    ts_ms INTEGER NOT NULL,
    event TEXT NOT NULL,
    PRIMARY KEY (run_id, seq)
);

CREATE TABLE inbox (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    task_id TEXT,
    run_id TEXT,
    message TEXT NOT NULL,
    count INTEGER NOT NULL DEFAULT 1,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL,
    resolved_ms INTEGER
);

CREATE TABLE meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
