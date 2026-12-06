-- What an agent does on its way to a chat answer (§6.8): the text it writes between tool calls
-- and its tool calls, one row per block of the stream, in the order of the run's lines (`seq`)
-- and blocks (`part`). Shown in the chat while the agent works; never part of the history a
-- fresh process gets. Removed with the run protocols (`protocol_keep_days`).
CREATE TABLE chat_steps (
    id TEXT PRIMARY KEY,
    chat_id TEXT NOT NULL REFERENCES chats(id),
    run_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    part INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('text', 'tool')),
    body TEXT NOT NULL,
    created_ms INTEGER NOT NULL
);
CREATE INDEX chat_steps_chat ON chat_steps(chat_id, created_ms);
