-- Read receipts on tasks: when a person last looked at a task. A task whose newest activity
-- (an edit, a status change or a comment) is later than that is unread for them. `read_ms = 0`
-- is "marked unread". Tasks nobody has read yet count as read up to `task_reads_since`, so an
-- update does not turn every existing task unread at once.
CREATE TABLE task_reads (
    user_id TEXT NOT NULL,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    read_ms INTEGER NOT NULL,
    PRIMARY KEY (user_id, task_id)
);
CREATE INDEX task_reads_task ON task_reads(task_id);
INSERT OR REPLACE INTO meta(key, value) VALUES ('task_reads_since', CAST(strftime('%s', 'now') AS INTEGER) * 1000);
