CREATE TABLE users (
    id TEXT PRIMARY KEY,
    email TEXT NOT NULL COLLATE NOCASE, -- not unique: the username is the login
    name TEXT NOT NULL,
    password_hash TEXT NOT NULL,
    instance_admin INTEGER NOT NULL DEFAULT 0,
    disabled INTEGER NOT NULL DEFAULT 0,
    created_ms INTEGER NOT NULL
);

CREATE TABLE sessions (
    token_hash TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id),
    expires_ms INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL
);
CREATE INDEX sessions_user ON sessions(user_id);

CREATE TABLE login_failures (
    email TEXT NOT NULL COLLATE NOCASE,
    ts_ms INTEGER NOT NULL
);
CREATE INDEX login_failures_email ON login_failures(email, ts_ms);

CREATE TABLE instance_audit (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    ts_ms INTEGER NOT NULL,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    target TEXT NOT NULL,
    detail TEXT NOT NULL
);
CREATE TRIGGER instance_audit_no_update BEFORE UPDATE ON instance_audit
BEGIN SELECT RAISE(ABORT, 'audit is append-only'); END;
CREATE TRIGGER instance_audit_no_delete BEFORE DELETE ON instance_audit
BEGIN SELECT RAISE(ABORT, 'audit is append-only'); END;
