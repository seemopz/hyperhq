-- Private notes (org model spec §9). No agent tool reads these tables.
CREATE TABLE notes (
    id TEXT PRIMARY KEY,
    author_id TEXT NOT NULL,
    body TEXT NOT NULL,
    -- Set once the note was turned into a task.
    task_id TEXT REFERENCES tasks(id),
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
);

CREATE TABLE note_shares (
    note_id TEXT NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('department', 'project', 'user')),
    target_id TEXT NOT NULL,
    PRIMARY KEY (note_id, kind, target_id)
);
