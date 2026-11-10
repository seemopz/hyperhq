-- People log in with a lowercase username; the e-mail is contact only. Directory accounts are
-- linked by the directory's stable id (docs/superpowers/specs/2026-11-10-usernames-design.md).
ALTER TABLE users ADD COLUMN username TEXT NOT NULL DEFAULT '';
UPDATE users SET username = lower(substr(email, 1, instr(email, '@') - 1));
CREATE UNIQUE INDEX users_username ON users(username);

ALTER TABLE users ADD COLUMN directory_id TEXT;
CREATE UNIQUE INDEX users_directory_id ON users(directory_id);

-- Set by the directory job, kept apart from `disabled`, which belongs to admins.
ALTER TABLE users ADD COLUMN directory_missing INTEGER NOT NULL DEFAULT 0;
