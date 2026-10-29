-- Pinned claude CLI versions (spec §6.10). Exactly one `active` at a time.
CREATE TABLE cli_versions (
    version TEXT PRIMARY KEY,
    path TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('candidate', 'active', 'previous', 'failed')),
    installed_ms INTEGER NOT NULL,
    checked_ms INTEGER,
    detail TEXT
);
