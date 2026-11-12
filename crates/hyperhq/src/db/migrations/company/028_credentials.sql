-- Claude credentials for runs (spec 2026-11-12): why a credential is skipped, and which one a run used.
CREATE TABLE credential_state (
    name TEXT PRIMARY KEY,
    -- exhausted (no end) or rate_limited (until until_ms)
    state TEXT NOT NULL,
    since_ms INTEGER NOT NULL,
    until_ms INTEGER
);
ALTER TABLE runs ADD COLUMN credential TEXT;
