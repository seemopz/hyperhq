-- Company-wide full-text search: one FTS5 table over task titles and descriptions, comments,
-- documents and result file names (`worker::search`). Triggers keep the first three in sync. Result
-- names live on disk: the worker writes them when a run ends, and once for existing tasks at the
-- next start (meta `search_results_pending`).
-- Self-contained, not external content: the base tables have TEXT keys, and VACUUM INTO (snapshots)
-- may renumber their implicit rowids.
-- shortcut: updates and deletes find their rows by scanning kind/id; add a key→rowid table if edits
-- ever get slow.
CREATE VIRTUAL TABLE search USING fts5(
    -- task, comment, document or result
    kind UNINDEXED,
    -- the task, comment or document id; for a result, its path below `results/`
    id UNINDEXED,
    -- the task it hangs on (NULL for documents)
    task_id UNINDEXED,
    title,
    body,
    tokenize = 'unicode61 remove_diacritics 2'
);

INSERT INTO search(kind, id, task_id, title, body) SELECT 'task', id, id, title, description FROM tasks;
INSERT INTO search(kind, id, task_id, title, body) SELECT 'comment', id, task_id, '', body FROM comments;
INSERT INTO search(kind, id, task_id, title, body) SELECT 'document', id, NULL, title, body FROM documents;
INSERT INTO meta(key, value) VALUES('search_results_pending', '1') ON CONFLICT(key) DO NOTHING;

CREATE TRIGGER search_task_insert AFTER INSERT ON tasks BEGIN
    INSERT INTO search(kind, id, task_id, title, body) VALUES('task', new.id, new.id, new.title, new.description);
END;
CREATE TRIGGER search_task_update AFTER UPDATE OF title, description ON tasks
WHEN old.title IS NOT new.title OR old.description IS NOT new.description BEGIN
    DELETE FROM search WHERE kind = 'task' AND id = old.id;
    INSERT INTO search(kind, id, task_id, title, body) VALUES('task', new.id, new.id, new.title, new.description);
END;
-- The task, its comments and its result names.
CREATE TRIGGER search_task_delete AFTER DELETE ON tasks BEGIN
    DELETE FROM search WHERE task_id = old.id;
END;

CREATE TRIGGER search_comment_insert AFTER INSERT ON comments BEGIN
    INSERT INTO search(kind, id, task_id, title, body) VALUES('comment', new.id, new.task_id, '', new.body);
END;
CREATE TRIGGER search_comment_update AFTER UPDATE OF body ON comments
WHEN old.body IS NOT new.body BEGIN
    DELETE FROM search WHERE kind = 'comment' AND id = old.id;
    INSERT INTO search(kind, id, task_id, title, body) VALUES('comment', new.id, new.task_id, '', new.body);
END;
CREATE TRIGGER search_comment_delete AFTER DELETE ON comments BEGIN
    DELETE FROM search WHERE kind = 'comment' AND id = old.id;
END;

CREATE TRIGGER search_document_insert AFTER INSERT ON documents BEGIN
    INSERT INTO search(kind, id, task_id, title, body) VALUES('document', new.id, NULL, new.title, new.body);
END;
CREATE TRIGGER search_document_update AFTER UPDATE OF title, body ON documents
WHEN old.title IS NOT new.title OR old.body IS NOT new.body BEGIN
    DELETE FROM search WHERE kind = 'document' AND id = old.id;
    INSERT INTO search(kind, id, task_id, title, body) VALUES('document', new.id, NULL, new.title, new.body);
END;
CREATE TRIGGER search_document_delete AFTER DELETE ON documents BEGIN
    DELETE FROM search WHERE kind = 'document' AND id = old.id;
END;
