-- Remote runners (mac remote runner design 2026-11-20): a runner dials out and runs agents'
-- CLIs itself. Only hashes of its pairing code and token are kept; the VM password is the
-- secret RUNNER_PASSWORD_<NAME>. `state` is what its last poll reported (JSON).
CREATE TABLE runners (
    name TEXT PRIMARY KEY,
    labels TEXT NOT NULL DEFAULT '[]',
    max_runs INTEGER NOT NULL DEFAULT 1,
    paused INTEGER NOT NULL DEFAULT 0,
    token_hash TEXT UNIQUE,
    code_hash TEXT UNIQUE,
    code_expires_ms INTEGER,
    state TEXT,
    last_poll_ms INTEGER,
    created_ms INTEGER NOT NULL
);

-- A task worked on a runner keeps its working copy there: its later runs go to that runner.
CREATE TABLE task_runners (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    runner TEXT NOT NULL
);
