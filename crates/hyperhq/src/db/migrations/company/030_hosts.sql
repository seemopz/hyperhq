-- Remote hosts agents work on over SSH (remote hosts design 2026-11-19), as JSON. The private key
-- is the secret HOST_KEY_<NAME>; health lives in the worker's memory only.
CREATE TABLE hosts (
    name TEXT PRIMARY KEY,
    config TEXT NOT NULL,
    updated_ms INTEGER NOT NULL
);
