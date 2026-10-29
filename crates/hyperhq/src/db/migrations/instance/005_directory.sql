-- Users whose sign-in LDAP vouches for (spec §14). An existing local user becomes one only when
-- an instance admin links it, so a directory entry cannot take over a local account by e-mail.
ALTER TABLE users ADD COLUMN directory INTEGER NOT NULL DEFAULT 0;
