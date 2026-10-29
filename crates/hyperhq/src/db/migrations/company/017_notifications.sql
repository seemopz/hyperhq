-- Outbox of messages to people about their inbox (spec §12): written in the same transaction as
-- the inbox item, handed to the front (which knows each person's channels) by a worker loop.
CREATE TABLE notifications (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    task_id TEXT,
    message TEXT NOT NULL,
    created_ms INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_ms INTEGER NOT NULL DEFAULT 0,
    sent_ms INTEGER
);
CREATE INDEX notifications_pending ON notifications (sent_ms, next_ms);
CREATE INDEX notifications_recent ON notifications (user_id, kind, task_id, created_ms);
