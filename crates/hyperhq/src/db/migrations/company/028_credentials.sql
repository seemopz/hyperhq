-- Claude credentials for runs (spec 2026-11-12): ordered lists per company and department. The value
-- is the vault secret `claude:<id>`.
CREATE TABLE credentials (
    id TEXT PRIMARY KEY,
    -- NULL: the company's list
    department_id TEXT REFERENCES departments(id),
    kind TEXT NOT NULL CHECK (kind IN ('api_key', 'subscription')),
    label TEXT NOT NULL,
    position INTEGER NOT NULL,
    created_ms INTEGER NOT NULL
);
-- Why a credential is skipped, by credential id (or `login`).
CREATE TABLE credential_state (
    name TEXT PRIMARY KEY,
    -- exhausted (no end) or rate_limited (until until_ms)
    state TEXT NOT NULL,
    since_ms INTEGER NOT NULL,
    until_ms INTEGER
);
ALTER TABLE runs ADD COLUMN credential TEXT;
