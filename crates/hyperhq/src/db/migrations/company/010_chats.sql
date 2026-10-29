CREATE TABLE chats (
    id TEXT PRIMARY KEY,
    agent_id TEXT NOT NULL REFERENCES agents(id),
    created_by TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    task_id TEXT REFERENCES tasks(id),
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
);
CREATE TABLE chat_messages (
    id TEXT PRIMARY KEY,
    chat_id TEXT NOT NULL REFERENCES chats(id),
    role TEXT NOT NULL CHECK (role IN ('user', 'agent', 'system')),
    author_id TEXT,
    body TEXT NOT NULL,
    created_ms INTEGER NOT NULL
);
CREATE INDEX chat_messages_chat ON chat_messages(chat_id, created_ms);
ALTER TABLE runs ADD COLUMN chat_id TEXT REFERENCES chats(id);
