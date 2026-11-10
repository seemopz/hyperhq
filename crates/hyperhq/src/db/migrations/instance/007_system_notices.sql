-- Notices about the instance itself for instance admins (the System inbox), e.g. a new claude CLI.
CREATE TABLE system_notices (
    id INTEGER PRIMARY KEY,
    -- One notice per subject, e.g. `cli_update:2.1.330`.
    key TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    body TEXT NOT NULL DEFAULT '',
    created_ms INTEGER NOT NULL,
    resolved_ms INTEGER,
    resolved_by TEXT
);
