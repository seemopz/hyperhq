CREATE TABLE accounts (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN ('subscription', 'api_key')),
    paused_until_ms INTEGER
);

CREATE TABLE companies (
    slug TEXT PRIMARY KEY,
    account_id TEXT NOT NULL REFERENCES accounts(id),
    created_ms INTEGER NOT NULL
);
