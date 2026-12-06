-- Steer (spec §6.4): a comment the agent's running run took while it worked, once the CLI
-- confirmed it. Such a comment wakes no run of its own, and a run resuming that run's session
-- is not given it again.
CREATE TABLE steered_comments (
    comment_id TEXT PRIMARY KEY REFERENCES comments(id) ON DELETE CASCADE,
    run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
    delivered_ms INTEGER NOT NULL
);
CREATE INDEX steered_comments_run ON steered_comments(run_id);
