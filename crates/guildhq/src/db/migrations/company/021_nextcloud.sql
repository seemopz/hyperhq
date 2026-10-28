-- Nextcloud Deck mirror (spec §4): where the instance is, which board belongs to which project,
-- and which card is which task (with what each side looked like at the last pass).
CREATE TABLE nextcloud_config (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    url TEXT NOT NULL,
    user TEXT NOT NULL
);
CREATE TABLE deck_boards (
    project_id TEXT PRIMARY KEY REFERENCES projects(id),
    board_id INTEGER NOT NULL,
    stacks TEXT NOT NULL
);
CREATE TABLE deck_cards (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    board_id INTEGER NOT NULL,
    card_id INTEGER NOT NULL,
    stack_id INTEGER NOT NULL,
    card_modified INTEGER NOT NULL,
    task_updated_ms INTEGER NOT NULL,
    UNIQUE (board_id, card_id)
);
