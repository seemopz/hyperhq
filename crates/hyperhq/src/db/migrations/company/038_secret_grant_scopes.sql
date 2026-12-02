-- Secrets are granted to everyone (`company`), a department or one agent; the grant alone delivers
-- them. Connectors stay with departments and projects. Project grants of secrets are dropped.
CREATE TABLE grants_new (
    scope TEXT NOT NULL CHECK (scope IN ('company', 'department', 'project', 'agent')),
    scope_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('secret', 'connector')),
    name TEXT NOT NULL,
    PRIMARY KEY (scope, scope_id, kind, name)
);
INSERT INTO grants_new SELECT scope, scope_id, kind, name FROM grants WHERE NOT (kind = 'secret' AND scope = 'project');
DROP TABLE grants;
ALTER TABLE grants_new RENAME TO grants;
-- A proposal applies only while its target is unchanged: the target's newest revision when it was
-- filed. Proposals filed before this have none and can only be rejected.
ALTER TABLE proposals ADD COLUMN base_rev INTEGER;
