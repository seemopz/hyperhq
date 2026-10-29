-- Each person's notification channels (spec §12): one row per kind, config as JSON.
CREATE TABLE user_channels (
    user_id TEXT NOT NULL REFERENCES users(id),
    kind TEXT NOT NULL,
    config TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (user_id, kind)
);
