-- Departments (org model §4). Every agent, project, routine and task belongs to one; "General" exists from the start.
CREATE TABLE departments (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    description TEXT NOT NULL DEFAULT '',
    -- The lead: one person or one agent.
    lead_user_id TEXT,
    lead_agent_id TEXT,
    created_ms INTEGER NOT NULL,
    -- Task runs of this department that may run at once; NULL: only the global limit.
    run_limit INTEGER CHECK (run_limit > 0),
    CHECK (lead_user_id IS NULL OR lead_agent_id IS NULL)
);
INSERT INTO departments(id, name, created_ms) VALUES('general', 'General', 0);

CREATE TABLE department_members (
    department_id TEXT NOT NULL REFERENCES departments(id),
    user_id TEXT NOT NULL,
    joined_ms INTEGER NOT NULL,
    PRIMARY KEY (department_id, user_id)
);

CREATE TABLE agents (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    model TEXT NOT NULL,
    effort TEXT NOT NULL,
    prompt TEXT NOT NULL,
    config TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    department_id TEXT NOT NULL REFERENCES departments(id)
);

CREATE TABLE tasks (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('open', 'in_progress', 'in_review', 'done', 'blocked', 'cancelled')),
    assignee_agent_id TEXT REFERENCES agents(id),
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL,
    department_id TEXT NOT NULL REFERENCES departments(id),
    -- 1: waits in its department's inbox for someone to assign it.
    triage INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX tasks_department ON tasks(department_id);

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
    created_ms INTEGER NOT NULL,
    -- Set when the run starts: its task's department (a chat: its agent's). Budgets, the run limit
    -- and grants read it. No foreign key: cost history outlives a deleted department.
    department_id TEXT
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
    resolved_ms INTEGER,
    -- 1: the admins were told that this approval has been open for a day.
    escalated INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
