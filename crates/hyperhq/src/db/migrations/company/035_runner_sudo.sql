-- Sudo approvals on a remote runner (mac remote runner design 2026-11-20, slice S5): the hash of
-- the root helper's own token, when the helper last polled, and whether agents may sudo unasked.
ALTER TABLE runners ADD COLUMN root_token_hash TEXT;
ALTER TABLE runners ADD COLUMN root_last_poll_ms INTEGER;
ALTER TABLE runners ADD COLUMN sudo INTEGER NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX runners_root_token ON runners(root_token_hash);

-- One command an agent asked to run as root (or brew as the runner's user). The yes or no is the
-- approval of the same id; only a row here makes an approval a sudo request. `run_id` is the run
-- that asked last (while a command runs: the run that started it).
CREATE TABLE sudo_commands (
    id TEXT PRIMARY KEY REFERENCES approvals(id) ON DELETE CASCADE,
    runner TEXT NOT NULL,
    run_id TEXT NOT NULL,
    command TEXT NOT NULL,
    reason TEXT NOT NULL,
    run_as TEXT NOT NULL CHECK (run_as IN ('root', 'admin')),
    -- asked: a call waits · parked: no call waits, a run will ask again · ready: the helper may
    -- fetch it · running: the helper has it, never handed out again · done: finished or closed
    state TEXT NOT NULL CHECK (state IN ('asked', 'parked', 'ready', 'running', 'done')),
    workdir TEXT,
    exit_code INTEGER,
    signal INTEGER,
    note TEXT,
    output TEXT,
    created_ms INTEGER NOT NULL,
    finished_ms INTEGER,
    -- When a call returned the result to the agent; NULL: not yet.
    delivered_ms INTEGER
);
CREATE INDEX sudo_commands_runner ON sudo_commands(runner, state);
